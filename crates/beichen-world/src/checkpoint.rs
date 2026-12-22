//! Tick-owned save batches. Unwinding drops unpublished snapshots. A durable batch
//! is handed to the fs-writer, which publishes one redo file before releasing
//! any region worker. Only the owning workers open live Anvil files. On restart
//! recovery runs before any world is opened, even if checkpointing was disabled.

use std::cell::RefCell;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use anyhow::{Context, Result, bail, ensure};
use crossbeam_channel::{Receiver, Sender, bounded};
use mc_data::math::ChunkPos;
use mc_world::RegionCache;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{chunkio::IoReq, fswriter, playerdata::PendingPlayer};

const FILE: &str = ".beichen-checkpoint";
const MAGIC: &[u8; 8] = b"BCHKPT01";
const MAX_BYTES: usize = 512 << 20;
const MAX_ROWS: usize = 1 << 20;

/// One immutable region write. `None` is an entity tombstone, never a terrain deletion.
struct Row {
    pos: ChunkPos,
    entity: bool,
    bytes: Option<Vec<u8>>,
}

impl Row {
    fn from_request(req: IoReq) -> Result<Self> {
        let mut bytes = Vec::new();
        let (pos, entity, bytes) = match req {
            IoReq::Save { pos, nbt } => (pos, false, Some(nbt)),
            IoReq::SaveOwned { pos, chunk } => {
                mc_world::write_chunk_nbt_bytes(&chunk, &mut bytes)?;
                (pos, false, Some(bytes))
            }
            IoReq::SaveEntities { pos, tag } => {
                if let Some(tag) = tag {
                    mc_nbt::write_named("", &tag, &mut bytes)?;
                    (pos, true, Some(bytes))
                } else {
                    (pos, true, None)
                }
            }
            _ => unreachable!("only persistence requests are staged"),
        };
        Ok(Self { pos, entity, bytes })
    }
}

fn apply(files: &mut RegionCache, pos: ChunkPos, entity: bool, bytes: Option<&[u8]>) -> Result<()> {
    if entity {
        crate::entityio::save_entity_chunk(files, pos, bytes, None).map_err(anyhow::Error::msg)?;
    } else {
        let file = files.get_or_open(crate::entityio::region_key(pos), true)?.context("missing region")?;
        file.write_chunk(pos, bytes.context("missing terrain payload")?)?;
    }
    Ok(())
}

/// FIFO barrier: an immediately following read may not overtake these writes.
pub struct WorkerBatch {
    committed: Receiver<Vec<Row>>,
    ack: Sender<Result<WorkerReply>>,
    shutdown: bool,
    // The encoder can fail before delivering even the first row. Keep
    // enough information at the FIFO barrier to complete every request.
    targets: Vec<(ChunkPos, bool)>,
}

enum WorkerReply {
    /// Indices omitted from a shutdown save. A regular tick is all or nothing.
    Admitted(Vec<usize>),
    Synced,
}

#[derive(Debug)]
struct Veto(ChunkPos, bool, String);

impl std::fmt::Display for Veto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "checkpoint target {:?} is quarantined: {}", self.0, self.2)
    }
}

impl std::error::Error for Veto {}

impl WorkerBatch {
    fn new(group: &Group, shutdown: bool) -> (Self, Sender<Vec<Row>>, Receiver<Result<WorkerReply>>) {
        let targets = group.requests.iter().map(|req| match req {
            IoReq::Save { pos, .. } | IoReq::SaveOwned { pos, .. } => (*pos, false),
            IoReq::SaveEntities { pos, .. } => (*pos, true),
            _ => unreachable!("only persistence requests are staged"),
        }).collect();
        let (send, committed) = bounded(1);
        let (ack, done) = bounded(1);
        (Self { committed, ack, targets, shutdown }, send, done)
    }

    pub(crate) fn run(
        self,
        terrain: &mut RegionCache,
        entities: &mut RegionCache,
        pending: &AtomicUsize,
        resp: &Sender<crate::chunkio::IoResp>,
        blocked: impl Fn(ChunkPos, bool) -> bool,
    ) {
        use crate::chunkio::IoResp;
        let mut skipped = Vec::new();
        let result: Result<()> = (|| {
            // Validate at the head of the worker FIFO, before encoding the
            // log. No reads or other writes can intervene until release.
            for (index, &(pos, entity)) in self.targets.iter().enumerate() {
                let reason = if blocked(pos, entity) {
                    "worker refused write".to_owned()
                } else {
                    let files = if entity { &mut *entities } else { &mut *terrain };
                    match files.admit_checkpoint(pos) {
                        Ok(()) => continue,
                        Err(e @ mc_world::anvil::AnvilError::MalformedHeader(_)) => e.to_string(),
                        Err(e) => return Err(e.into()),
                    }
                };
                if !self.shutdown {
                    return Err(Veto(pos, entity, reason).into());
                }
                // No next tick can retry healthy rows during shutdown.
                // Exclude only permanently unsafe targets from the cut.
                tracing::error!(?pos, entity, %reason, "quarantined target omitted from shutdown save");
                skipped.push(index);
            }
            self.ack.send(Ok(WorkerReply::Admitted(skipped.clone())))
                .map_err(|_| anyhow::anyhow!("checkpoint abandoned"))?;
            for row in self.committed.recv()? {
                let files = if row.entity { &mut *entities } else { &mut *terrain };
                apply(files, row.pos, row.entity, row.bytes.as_deref())?;
            }
            terrain.sync_all()?;
            entities.sync_all()?;
            Ok(())
        })();
        // No success acknowledgement before sync. On an abandoned vote,
        // encode error, or partial write, callers must retry *all* affected
        // targets, not just the one where the writer stopped.
        let mut skipped = skipped.into_iter().peekable();
        for (index, (pos, entity)) in self.targets.into_iter().enumerate() {
            let error = if skipped.next_if_eq(&index).is_some() {
                Some("shutdown target quarantined".to_owned())
            } else {
                result.as_ref().err().map(|e| {
                    if e.downcast_ref::<Veto>().is_some_and(|bad| (bad.0, bad.1) != (pos, entity)) {
                        "checkpoint not stored: another target vetoed the batch".to_owned()
                    } else {
                        format!("checkpoint not stored: {e:#}")
                    }
                })
            };
            if entity {
                let _ = resp.send(IoResp::EntitiesSaved { pos, error });
            } else {
                pending.fetch_sub(1, Ordering::Relaxed);
                let _ = resp.send(IoResp::Saved { pos, error });
            }
        }
        let _ = self.ack.send(result.map(|()| WorkerReply::Synced));
    }
}

struct Group {
    dir: PathBuf,
    sender: Sender<IoReq>,
    requests: Vec<IoReq>,
    pending: Arc<AtomicUsize>,
}

#[derive(Default)]
struct Batch {
    players: Vec<PendingPlayer>,
    groups: Vec<Group>,
    after: Vec<Box<dyn FnOnce() + Send>>,
}

struct Staging {
    journal: Option<Arc<Journal>>,
    shutdown: bool,
    batch: Batch,
}

thread_local! {
    static STAGING: RefCell<Option<Staging>> = const { RefCell::new(None) };
}

/// Per-server state. Do not poison unrelated worlds in embedded hosts, or
/// a subsequent boot that successfully replayed a previous committed batch.
pub struct Journal {
    root: Arc<Path>,
    failed: AtomicBool,
    outstanding: AtomicUsize,
    rejected: AtomicUsize,
}

impl Journal {
    pub fn new(root: impl Into<Arc<Path>>) -> Arc<Self> {
        Arc::new(Self {
            root: root.into(),
            failed: AtomicBool::new(false),
            outstanding: AtomicUsize::new(0),
            rejected: AtomicUsize::new(0),
        })
    }

    /// Coalesce periodic captures when the writer hasn't finished the
    /// previous cut. Existing autosaves and explicit flushes are never lost.
    pub fn can_snapshot(&self) -> bool {
        self.outstanding.load(Ordering::Acquire) == 0 && !self.failed()
    }

    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    pub fn rejections(&self) -> usize {
        self.rejected.load(Ordering::Acquire)
    }
}

struct Ticket(Arc<Journal>);

impl Drop for Ticket {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.failed.store(true, Ordering::Release);
        }
        self.0.outstanding.fetch_sub(1, Ordering::Release);
    }
}

#[must_use]
pub struct TickBatch {
    // Must be completed on the same thread even when the host is embedded.
    _local: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl TickBatch {
    pub fn begin(journal: Option<&Arc<Journal>>) -> Self {
        Self::start(journal, false)
    }

    /// The final cut has no later retry. Save every admissible target
    /// together, leaving quarantined records untouched and reported.
    pub fn begin_shutdown(journal: &Arc<Journal>) -> Self {
        Self::start(Some(journal), true)
    }

    fn start(journal: Option<&Arc<Journal>>, shutdown: bool) -> Self {
        STAGING.with_borrow_mut(|slot| {
            assert!(slot.is_none(), "nested tick checkpoint");
            *slot = Some(Staging { journal: journal.cloned(), shutdown, batch: Batch::default() });
        });
        Self { _local: std::marker::PhantomData }
    }

    pub fn commit(self) {
        publish();
    }
}

impl Drop for TickBatch {
    fn drop(&mut self) {
        if let Some(staged) = STAGING.take() {
            for player in staged.batch.players { player.discard(); }
            for group in staged.batch.groups {
                let count = group.requests.iter().filter(|r| !matches!(r, IoReq::SaveEntities { .. })).count();
                group.pending.fetch_sub(count, Ordering::Relaxed);
            }
        }
    }
}

pub(crate) fn player(write: PendingPlayer) {
    STAGING.with_borrow_mut(|slot| match slot {
        Some(staged) => staged.batch.players.push(write),
        None => write.queue(),
    });
}

pub(crate) fn region(tx: &Sender<IoReq>, dir: &Path, pending: &Arc<AtomicUsize>, req: IoReq) {
    let terrain = !matches!(req, IoReq::SaveEntities { .. });
    if terrain {
        pending.fetch_add(1, Ordering::Relaxed);
    }
    STAGING.with_borrow_mut(|slot| {
        let Some(staged) = slot else {
            if tx.send(req).is_err() && terrain {
                pending.fetch_sub(1, Ordering::Relaxed);
            }
            return;
        };
        let groups = &mut staged.batch.groups;
        if let Some(group) = groups.iter_mut().find(|g| g.sender.same_channel(tx)) {
            group.requests.push(req);
        } else {
            groups.push(Group { dir: dir.into(), sender: tx.clone(), requests: vec![req], pending: pending.clone() });
        }
    });
}

fn send_ordered(tx: &Sender<IoReq>, req: IoReq) {
    if let Err(crossbeam_channel::SendError(IoReq::Fence(fence))) = tx.send(req) {
        fence.arrive();
    }
}

/// Keep dependent reads and asynchronous fences behind already staged saves.
pub(crate) fn ordered(tx: &Sender<IoReq>, req: IoReq) {
    STAGING.with_borrow_mut(|slot| {
        if let Some(staged) = slot
            && let Some(group) = staged.batch.groups.iter().find(|g| g.sender.same_channel(tx))
        {
            // Shutdown waits for entity reads *before* committing the cut.
            // A hook may already have staged saves on this worker. Forward
            // the newest matching payload, never wait on our own commit.
            if staged.shutdown && let IoReq::LoadEntities(pos) = req {
                let staged_tag = group.requests.iter().rev().find_map(|r| match r {
                    IoReq::SaveEntities { pos: p, tag } if *p == pos => Some(tag),
                    _ => None,
                });
                let read = match staged_tag {
                    Some(tag) => IoReq::LoadStagedEntities(pos, tag.clone()),
                    None => req,
                };
                send_ordered(tx, read);
                return;
            }
            let tx = tx.clone();
            staged.batch.after.push(Box::new(move || send_ordered(&tx, req)));
        } else {
            send_ordered(tx, req);
        }
    });
}

/// A hook draining its own files must not publish the half-built shutdown
/// snapshot. A normal tick's synchronous save still publishes immediately.
pub(crate) fn publish_before_drain() {
    if !STAGING.with_borrow(|slot| slot.as_ref().is_some_and(|s| s.shutdown)) {
        publish();
    }
}

/// An explicit synchronous save/flush is also a publication boundary.
pub(crate) fn publish() {
    let Some((root, shutdown, batch)) = STAGING.with_borrow_mut(|slot| {
        let staged = slot.as_mut()?;
        if staged.batch.groups.is_empty() && staged.batch.players.is_empty() { return None; }
        Some((staged.journal.clone(), staged.shutdown, std::mem::take(&mut staged.batch)))
    }) else { return };
    let Batch { players, groups, after } = batch;
    if let Some(journal) = root {
        let work: Vec<_> = groups.into_iter().map(|group| {
            let (batch, send, done) = WorkerBatch::new(&group, shutdown);
            if let Err(crossbeam_channel::SendError(IoReq::Checkpoint(batch))) =
                group.sender.send(IoReq::Checkpoint(batch))
            {
                let count = batch.targets.iter().filter(|(_, entity)| !entity).count();
                group.pending.fetch_sub(count, Ordering::Relaxed);
            }
            (group, send, done)
        }).collect();
        journal.outstanding.fetch_add(1, Ordering::AcqRel);
        let ticket = Ticket(journal);
        fswriter::submit(move || {
            let journal = &ticket.0;
            if journal.failed() {
                return;
            }
            match write_batch(&journal.root, players, work) {
                Ok(skipped) => {
                    if skipped != 0 {
                        journal.rejected.fetch_add(skipped, Ordering::Release);
                    }
                }
                Err(e) if e.is::<Veto>() => {
                    // Nothing was published. Failed rows are reported by
                    // each worker, including siblings on other workers.
                    journal.rejected.fetch_add(1, Ordering::Release);
                    tracing::warn!("checkpoint rejected before publication: {e:#}");
                }
                Err(e) => {
                    journal.failed.store(true, Ordering::Release);
                    tracing::error!("checkpoint failed; refusing further writes: {e:#}");
                }
            }
        });
    } else {
        for player in players { player.queue(); }
        for group in groups {
            for req in group.requests {
                group.sender.send(req).expect("chunk writer stopped during tick");
            }
        }
    }
    for submit in after { submit(); }
}

type Work = (Group, Sender<Vec<Row>>, Receiver<Result<WorkerReply>>);

fn write_batch(root: &Path, players: Vec<PendingPlayer>, work: Vec<Work>) -> Result<usize> {
    let path = root.join(FILE);
    ensure!(!path.try_exists()?, "unrecovered checkpoint at {}", path.display());
    let count = work.iter().map(|(group, ..)| group.requests.len()).sum::<usize>() + players.len();
    ensure!(count <= MAX_ROWS, "too many checkpoint records");
    let mut log = MAGIC.to_vec();
    let mut player_files = Vec::with_capacity(players.len());
    for player in players {
        ensure!(player.path == crate::playerdata::path_for(root, &player.uuid), "player outside checkpoint root");
        let bytes = player.encode()?;
        log.push(0);
        log.extend_from_slice(player.uuid.as_bytes());
        field(&mut log, &bytes)?;
        player_files.push((player, bytes));
    }
    let mut batches = Vec::with_capacity(work.len());
    let mut skipped = 0;
    for (group, send, done) in work {
        let WorkerReply::Admitted(excluded) = done.recv()?? else {
            bail!("region worker skipped admission");
        };
        skipped += excluded.len();
        let dir = group.dir.strip_prefix(root).context("region outside checkpoint root")?;
        let name = dir.to_str().context("non-UTF-8 region path")?.replace('\\', "/");
        region_path(root, &name)?;
        let mut rows = Vec::with_capacity(group.requests.len() - excluded.len());
        let mut excluded = excluded.into_iter().peekable();
        for (index, req) in group.requests.into_iter().enumerate() {
            if excluded.next_if_eq(&index).is_some() {
                continue;
            }
            let row = Row::from_request(req)?;
            log.push(if row.entity { 2 } else { 1 });
            field(&mut log, name.as_bytes())?;
            log.extend_from_slice(&row.pos.x.to_le_bytes());
            log.extend_from_slice(&row.pos.z.to_le_bytes());
            field(&mut log, row.bytes.as_deref().unwrap_or_default())?;
            rows.push(row);
        }
        batches.push((send, done, rows));
    }
    seal(&mut log);
    fswriter::replace_file(&path, None, &log)?;
    drop(log);
    for (player, bytes) in player_files { player.land(&bytes)?; }
    for (send, _, rows) in &mut batches {
        send.send(std::mem::take(rows)).map_err(|_| anyhow::anyhow!("region worker stopped"))?;
    }
    for (_, ack, _) in batches {
        ensure!(matches!(ack.recv()??, WorkerReply::Synced), "missing region sync acknowledgement");
    }
    fswriter::remove_file_durable(&path)?;
    Ok(skipped)
}

fn field(log: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    ensure!(log.len() + 4 + bytes.len() + 32 <= MAX_BYTES, "checkpoint exceeds {MAX_BYTES} bytes");
    log.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    log.extend_from_slice(bytes);
    Ok(())
}

fn seal(log: &mut Vec<u8>) {
    let digest = Sha256::digest(&*log);
    log.extend_from_slice(&digest);
}

fn region_path(root: &Path, name: &str) -> Result<PathBuf> {
    let path = Path::new(name);
    ensure!(name == "region" || (name.starts_with("dimensions/") && name.ends_with("/region")), "invalid checkpoint region");
    ensure!(path.components().all(|c| matches!(c, Component::Normal(_))), "invalid checkpoint path");
    Ok(root.join(path))
}

fn read_field<'a>(input: &mut &'a [u8]) -> Result<&'a [u8]> {
    let mut len = [0; 4];
    input.read_exact(&mut len)?;
    input.split_off(..u32::from_le_bytes(len) as usize).context("truncated checkpoint field")
}

/// Reapply a committed record idempotently. Never replace a damaged journal
/// with a fresh one or open the world after incomplete recovery.
pub fn recover(root: &Path) -> Result<()> {
    let path = root.join(FILE);
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let mut bytes = Vec::new();
    file.take((MAX_BYTES + 1) as u64).read_to_end(&mut bytes)?;
    ensure!((MAGIC.len() + 32..=MAX_BYTES).contains(&bytes.len()), "invalid checkpoint length");
    let (body, digest) = bytes.split_at(bytes.len() - 32);
    ensure!(&Sha256::digest(body)[..] == digest, "damaged checkpoint checksum");
    let mut input = body.strip_prefix(MAGIC).context("unsupported checkpoint version")?;
    let mut rows = Vec::new();
    while !input.is_empty() {
        ensure!(rows.len() < MAX_ROWS, "too many checkpoint records");
        let kind = input[0];
        input = &input[1..];
        let target = match kind {
            0 => {
                let mut id = [0; 16];
                input.read_exact(&mut id)?;
                (crate::playerdata::path_for(root, &Uuid::from_bytes(id)), None)
            }
            1 | 2 => {
                let mut dir = region_path(root, std::str::from_utf8(read_field(&mut input)?)?)?;
                if kind == 2 { dir = crate::entityio::entity_dir(&dir); }
                let mut x = [0; 4];
                let mut z = [0; 4];
                input.read_exact(&mut x)?;
                input.read_exact(&mut z)?;
                (dir, Some(ChunkPos::new(i32::from_le_bytes(x), i32::from_le_bytes(z))))
            }
            _ => bail!("unknown checkpoint record {kind}"),
        };
        let data = read_field(&mut input)?;
        ensure!(kind == 2 || !data.is_empty(), "empty checkpoint record");
        rows.push((kind, target, data));
    }
    tracing::warn!("recovering {} committed records at {}", rows.len(), path.display());
    let mut regions = std::collections::HashMap::new();
    for (kind, (target, pos), data) in rows {
        if let Some(pos) = pos {
            use std::collections::hash_map::Entry;
            let files = match regions.entry(target) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    // Replay runs before World::open creates dimension directories.
                    std::fs::create_dir_all(entry.key())?;
                    let cache = RegionCache::new(entry.key());
                    entry.insert(cache)
                }
            };
            files.prepare_replay(pos)?;
            apply(files, pos, kind == 2, (!data.is_empty()).then_some(data))?;
        } else {
            fswriter::replace_file(&target, None, data)?;
        }
    }
    for files in regions.values_mut() { files.sync_all()?; }
    fswriter::remove_file_durable(&path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunkio::{ChunkIo, IoResp};
    use crate::playerdata::{PlayerData, path_for, write_player_data};
    use mc_world::{Chunk, chunk::HeightRange};

    fn fixture() -> Arc<Path> {
        let dir = std::env::temp_dir().join(format!("beichen-checkpoint-{}-{}", std::process::id(), fswriter::next_seq()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.into()
    }

    #[test]
    fn panic_discards_unpublished_player_and_terrain() {
        let root = fixture();
        let io = ChunkIo::spawn(root.to_path_buf(), 1, HeightRange::OVERWORLD);
        let id = Uuid::from_u128(7);
        let pos = ChunkPos::new(0, 0);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _batch = TickBatch::begin(Some(&Journal::new(root.clone())));
            let mut data = PlayerData::empty();
            data.root.put_str("test_item", "gold");
            write_player_data(&root, &id, &data).unwrap();
            io.save_owned(pos, Box::new(Chunk::new(pos, HeightRange::OVERWORLD)));
            panic!("fault between inventory removal and destination insertion");
        }));
        assert!(result.is_err());
        io.shutdown();
        assert!(fswriter::drain());
        assert!(!root.join(FILE).exists());
        assert!(!root.join("region/r.0.0.mca").exists());
        assert!(!path_for(&root, &id).exists());
        assert!(crate::playerdata::read_player_data(&root, &id).root.get("test_item").is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dependent_loads_observe_the_committed_batch_across_workers() {
        let root = fixture();
        let io = ChunkIo::spawn(root.to_path_buf(), 2, HeightRange::OVERWORLD);
        let id = Uuid::from_u128(13);
        let batch = TickBatch::begin(Some(&Journal::new(root.clone())));
        write_player_data(&root, &id, &PlayerData::empty()).unwrap();
        let positions = [ChunkPos::new(0, 0), ChunkPos::new(-32, 0)];
        for pos in positions {
            let mut entity = mc_nbt::Compound::new();
            entity.put_str("id", "minecraft:chicken");
            io.save_owned(pos, Box::new(Chunk::new(pos, HeightRange::OVERWORLD)));
            io.save_entities(pos, Some(crate::entityio::chunk_entities_nbt(pos, vec![entity])));
            io.load(pos, false);
            io.load_entities(pos);
        }
        batch.commit();
        let responses = io.flush_and_wait();
        assert!(fswriter::drain());
        assert!(path_for(&root, &id).exists());
        assert!(!root.join(FILE).exists());
        for pos in positions {
            assert!(responses.iter().any(|r| matches!(r, IoResp::Loaded { pos: p, chunk: Some(_), error: None, .. } if *p == pos)));
            assert!(responses.iter().any(|r| matches!(r, IoResp::EntitiesLoaded { pos: p, entities: Some(tags), error: None }
                if *p == pos && tags[0].get_str("id") == Some("minecraft:chicken"))));
        }
        assert_eq!(io.pending_saves(), 0);
        io.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn shutdown_hook_saves_do_not_block_reads_or_publish_on_file_drain() {
        let root = fixture();
        let id = Uuid::from_u128(31);
        let batch = TickBatch::begin_shutdown(&Journal::new(root.clone()));
        let pending = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = bounded(4);
        let pos = ChunkPos::new(1, 0);
        let other = ChunkPos::new(2, 0);
        write_player_data(&root, &id, &PlayerData::empty()).unwrap();
        let tag = crate::entityio::chunk_entities_nbt(pos, vec![mc_nbt::Compound::new()]);
        region(&tx, &root, &pending, IoReq::SaveEntities { pos, tag: Some(tag) });
        region(&tx, &root, &pending, IoReq::SaveEntities { pos, tag: None });
        ordered(&tx, IoReq::LoadEntities(pos));
        ordered(&tx, IoReq::LoadEntities(other));
        assert!(matches!(rx.try_recv(), Ok(IoReq::LoadStagedEntities(p, None)) if p == pos));
        assert!(matches!(rx.try_recv(), Ok(IoReq::LoadEntities(p)) if p == other));
        assert!(fswriter::drain());
        assert!(!path_for(&root, &id).exists());
        assert!(rx.is_empty());
        drop(batch);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn quarantine_veto_prevents_even_the_first_region_from_landing() {
        let root = fixture();
        let pos = ChunkPos::new(1, 0);
        std::thread::scope(|scope| {
            let mut work = Vec::new();
            for blocked in [false, true] {
                let (resp, responses) = crossbeam_channel::unbounded();
                let dir = if blocked { root.join("dimensions/test/a/region") } else { root.join("region") };
                let pending = Arc::new(AtomicUsize::new(1));
                let group = Group {
                    dir: dir.clone(),
                    sender: bounded(1).0,
                    requests: vec![IoReq::SaveOwned { pos, chunk: Box::new(Chunk::new(pos, HeightRange::OVERWORLD)) }],
                    pending: pending.clone(),
                };
                let (batch, send, done) = WorkerBatch::new(&group, false);
                work.push((group, send, done));
                scope.spawn(move || {
                    let mut entities = RegionCache::new(crate::entityio::entity_dir(&dir));
                    let mut terrain = RegionCache::new(dir);
                    batch.run(&mut terrain, &mut entities, &pending, &resp, |_, _| blocked);
                    assert!(matches!(responses.try_recv(), Ok(IoResp::Saved { error: Some(_), .. })));
                    assert_eq!(pending.load(Ordering::Relaxed), 0);
                });
            }
            let err = write_batch(&root, Vec::new(), work).unwrap_err();
            assert!(err.to_string().contains("quarantined"));
        });
        assert!(!root.join(FILE).exists());
        assert!(!root.join("region/r.0.0.mca").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn aborted_checkpoint_releases_all_pending_and_next_tick_can_save() {
        let root = fixture();
        let io = ChunkIo::spawn(root.to_path_buf(), 1, HeightRange::OVERWORLD);
        let journal = Journal::new(root.clone());
        let bad = ChunkPos::new(0, 0);
        let ok = ChunkPos::new(32, 0);
        let damaged = root.join("region/r.0.0.mca");
        std::fs::create_dir_all(damaged.parent().unwrap()).unwrap();
        std::fs::write(&damaged, [23; 48]).unwrap();
        io.load(bad, false);
        assert!(io.flush_and_wait().iter().any(|r| matches!(r, IoResp::Loaded { error: Some(_), .. })));
        let tick = TickBatch::begin(Some(&journal));
        for pos in [bad, ok] {
            io.save_owned(pos, Box::new(Chunk::new(pos, HeightRange::OVERWORLD)));
        }
        tick.commit();
        let responses = io.flush_and_wait();
        assert!(fswriter::drain());
        assert_eq!(responses.iter().filter(|r| matches!(r, IoResp::Saved { error: Some(_), .. })).count(), 2);
        assert_eq!(io.pending_saves(), 0);
        assert_eq!(journal.rejections(), 1);
        assert!(journal.can_snapshot());
        assert!(!root.join(FILE).exists());
        assert_eq!(std::fs::read(&damaged).unwrap(), [23; 48]);
        let tick = TickBatch::begin(Some(&journal));
        io.save_owned(ok, Box::new(Chunk::new(ok, HeightRange::OVERWORLD)));
        io.load(ok, false);
        tick.commit();
        assert!(io.flush_and_wait().iter().any(|r| matches!(r, IoResp::Loaded { chunk: Some(_), error: None, .. })));
        assert!(fswriter::drain() && journal.can_snapshot());
        io.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn shutdown_skips_only_bad_slots_across_dimensions_and_saves_player() {
        let root = fixture();
        let other_dir = root.join("dimensions/test/a");
        let primary = ChunkIo::spawn(root.to_path_buf(), 1, HeightRange::OVERWORLD);
        let other = ChunkIo::spawn(other_dir.clone(), 1, HeightRange::OVERWORLD);
        let damaged = root.join("region/r.0.0.mca");
        std::fs::create_dir_all(damaged.parent().unwrap()).unwrap();
        let mut header = vec![0u8; 8192];
        header[..4].copy_from_slice(&((1u32 << 8) | 1).to_be_bytes());
        std::fs::write(&damaged, &header).unwrap();
        let bad = ChunkPos::new(0, 0);
        let good = ChunkPos::new(1, 0);
        let id = Uuid::from_u128(22);
        let journal = Journal::new(root.clone());
        let cut = TickBatch::begin_shutdown(&journal);
        write_player_data(&root, &id, &PlayerData::empty()).unwrap();
        for (io, pos) in [(&primary, good), (&primary, bad), (&other, bad)] {
            io.save_owned(pos, Box::new(Chunk::new(pos, HeightRange::OVERWORLD)));
        }
        let mut item = mc_nbt::Compound::new();
        item.put_str("id", "minecraft:item");
        primary.save_entities(good, Some(crate::entityio::chunk_entities_nbt(good, vec![item])));
        assert!(!path_for(&root, &id).exists());
        cut.commit();
        assert!(fswriter::drain() && journal.can_snapshot());
        assert_eq!(journal.rejections(), 1);
        assert!(path_for(&root, &id).is_file());
        assert!(!root.join(FILE).exists());
        let responses = primary.flush_and_wait();
        assert!(responses.iter().any(|r| matches!(r, IoResp::Saved { pos, error: Some(_) } if *pos == bad)));
        assert!(responses.iter().any(|r| matches!(r, IoResp::Saved { pos, error: None } if *pos == good)));
        assert_eq!(primary.pending_saves() + other.pending_saves(), 0);
        primary.shutdown();
        other.shutdown();
        assert_eq!(&std::fs::read(&damaged).unwrap()[..4], &header[..4]);
        for (dir, pos) in [(root.to_path_buf(), good), (other_dir, bad)] {
            let io = ChunkIo::spawn(dir, 1, HeightRange::OVERWORLD);
            io.load(pos, false);
            io.load_entities(pos);
            let result = io.flush_and_wait();
            assert!(result.iter().any(|r| matches!(r, IoResp::Loaded { chunk: Some(_), error: None, .. })));
            if pos == good {
                assert!(result.iter().any(|r| matches!(r, IoResp::EntitiesLoaded { entities: Some(tags), .. }
                    if tags[0].get_str("id") == Some("minecraft:item"))));
            }
            io.shutdown();
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_player_landing_replays_whole_shutdown_cut_except_quarantine() {
        let root = fixture();
        let other_dir = root.join("dimensions/test/a");
        let primary = ChunkIo::spawn(root.to_path_buf(), 1, HeightRange::OVERWORLD);
        let other = ChunkIo::spawn(other_dir.clone(), 1, HeightRange::OVERWORLD);
        let id = Uuid::from_u128(23);
        let pos = ChunkPos::new(0, 0);
        let bad = root.join("region/r.0.0.mca");
        std::fs::create_dir_all(bad.parent().unwrap()).unwrap();
        std::fs::write(&bad, [9; 48]).unwrap();
        // Force failure between sealing the redo file and releasing any
        // region worker. Recovery must include the drop and both levels.
        let obstacle = root.join("players");
        std::fs::write(&obstacle, b"not a directory").unwrap();
        let journal = Journal::new(root.clone());
        let cut = TickBatch::begin_shutdown(&journal);
        write_player_data(&root, &id, &PlayerData::empty()).unwrap();
        primary.save_owned(pos, Box::new(Chunk::new(pos, HeightRange::OVERWORLD)));
        other.save_owned(pos, Box::new(Chunk::new(pos, HeightRange::OVERWORLD)));
        let mut item = mc_nbt::Compound::new();
        item.put_str("id", "minecraft:item");
        primary.save_entities(pos, Some(crate::entityio::chunk_entities_nbt(pos, vec![item])));
        cut.commit();
        assert!(fswriter::drain() && journal.failed());
        primary.shutdown();
        other.shutdown();
        assert!(root.join(FILE).exists());
        assert!(!other_dir.join("region/r.0.0.mca").exists());
        assert!(!root.join("entities/r.0.0.mca").exists());
        std::fs::remove_file(obstacle).unwrap();
        recover(&root).unwrap();
        assert!(path_for(&root, &id).is_file());
        assert_eq!(std::fs::read(bad).unwrap(), [9; 48]);
        assert!(!root.join(FILE).exists());
        let primary = ChunkIo::spawn(root.to_path_buf(), 1, HeightRange::OVERWORLD);
        let other = ChunkIo::spawn(other_dir, 1, HeightRange::OVERWORLD);
        primary.load_entities(pos);
        other.load(pos, false);
        assert!(primary.flush_and_wait().iter().any(|r| matches!(r, IoResp::EntitiesLoaded { entities: Some(tags), .. }
            if tags[0].get_str("id") == Some("minecraft:item"))));
        assert!(other.flush_and_wait().iter().any(|r| matches!(r, IoResp::Loaded { chunk: Some(_), error: None, .. })));
        primary.shutdown();
        other.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mid_apply_failure_completes_unattempted_siblings_too() {
        let root = fixture();
        let dir = root.join("region");
        std::fs::create_dir_all(&dir).unwrap();
        let positions = [ChunkPos::new(0, 0), ChunkPos::new(32, 0), ChunkPos::new(64, 0)];
        let pending = Arc::new(AtomicUsize::new(positions.len()));
        let group = Group {
            dir: dir.clone(),
            sender: bounded(1).0,
            requests: positions.iter().map(|&pos| IoReq::Save { pos, nbt: vec![1, 2, 3] }).collect(),
            pending: pending.clone(),
        };
        let (worker, rows, ack) = WorkerBatch::new(&group, false);
        let (resp, responses) = crossbeam_channel::unbounded();
        std::thread::scope(|scope| {
            let mut terrain = RegionCache::new(&dir);
            let mut entities = RegionCache::new(crate::entityio::entity_dir(&dir));
            let counter = pending.clone();
            scope.spawn(move || worker.run(&mut terrain, &mut entities, &counter, &resp, |_, _| false));
            assert!(matches!(ack.recv().unwrap().unwrap(), WorkerReply::Admitted(_)));
            // The path becomes unwritable after a successful admission vote.
            std::fs::create_dir(dir.join("r.1.0.mca")).unwrap();
            rows.send(group.requests.into_iter().map(|req| Row::from_request(req).unwrap()).collect()).unwrap();
            assert!(ack.recv().unwrap().is_err());
        });
        assert_eq!(pending.load(Ordering::Relaxed), 0);
        assert_eq!(responses.try_iter().filter(|r| matches!(r, IoResp::Saved { error: Some(_), .. })).count(), 3);
        assert!(dir.join("r.0.0.mca").exists());
        assert!(!dir.join("r.2.0.mca").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_failed_world_does_not_poison_other_writers_or_overwrite_redo() {
        let root = fixture();
        let other = fixture();
        let id = Uuid::from_u128(77);
        let broken = Journal::new(root.clone());
        let healthy = Journal::new(other.clone());
        std::fs::write(root.join(FILE), b"keep").unwrap();
        for journal in [&broken, &healthy] {
            let batch = TickBatch::begin(Some(journal));
            write_player_data(&journal.root, &id, &PlayerData::empty()).unwrap();
            batch.commit();
        }
        assert!(fswriter::drain());
        assert!(broken.failed());
        assert!(healthy.can_snapshot());
        assert_eq!(std::fs::read(root.join(FILE)).unwrap(), b"keep");
        assert!(!path_for(&root, &id).exists());
        assert!(path_for(&other, &id).exists());
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(other).unwrap();
    }

    #[test]
    fn sealed_redo_repairs_torn_new_region_and_unwritten_target_sectors() {
        let root = fixture();
        let dir = root.join("region");
        std::fs::create_dir_all(&dir).unwrap();
        let pos = ChunkPos::new(0, 0);
        let mut bytes = Vec::new();
        mc_world::write_chunk_nbt_bytes(&Chunk::new(pos, HeightRange::OVERWORLD), &mut bytes).unwrap();
        let mut log = MAGIC.to_vec();
        log.push(1);
        field(&mut log, b"region").unwrap();
        log.extend_from_slice(&[0; 8]);
        field(&mut log, &bytes).unwrap();
        seal(&mut log);
        for size in [96, 8192, 12288] {
            let mut torn = vec![0; size];
            if size >= 8192 {
                torn[..4].copy_from_slice(&513u32.to_be_bytes());
            }
            std::fs::write(dir.join("r.0.0.mca"), torn).unwrap();
            std::fs::write(root.join(FILE), &log).unwrap();
            recover(&root).unwrap();
            let mut files = RegionCache::new(&dir);
            let file = files.get_or_open((0, 0), false).unwrap().unwrap();
            let mut scratch = mc_world::ReadScratch::new();
            assert_eq!(file.read_chunk(pos, &mut scratch).unwrap(), Some(bytes.as_slice()));
            assert!(!root.join(FILE).exists());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recovery_restores_terrain_and_entity_tombstones_in_the_right_dimension() {
        let root = fixture();
        let name = "dimensions/minecraft/the_nether/region";
        let dir = root.join(name);
        let pos = ChunkPos::new(-34, 15);
        let mut bytes = Vec::new();
        mc_world::write_chunk_nbt_bytes(&Chunk::new(pos, HeightRange::OVERWORLD), &mut bytes).unwrap();
        let mut entity = mc_nbt::Compound::new();
        entity.put_str("id", "minecraft:chicken");
        let mut entities = Vec::new();
        mc_nbt::write_named("", &crate::entityio::chunk_entities_nbt(pos, vec![entity]), &mut entities).unwrap();
        for payload in [&entities[..], &[]] {
            let mut log = MAGIC.to_vec();
            for (kind, data) in [(1, &bytes[..]), (2, payload)] {
                log.push(kind);
                field(&mut log, name.as_bytes()).unwrap();
                log.extend_from_slice(&pos.x.to_le_bytes());
                log.extend_from_slice(&pos.z.to_le_bytes());
                field(&mut log, data).unwrap();
            }
            seal(&mut log);
            std::fs::write(root.join(FILE), log).unwrap();
            recover(&root).unwrap();
            assert!(dir.join("r.-2.0.mca").is_file());
            assert!(!root.join("region").exists());
            let mut files = RegionCache::new(crate::entityio::entity_dir(&dir));
            let tags = crate::entityio::load_entity_chunk(&mut files, pos, &mut mc_world::ReadScratch::new()).unwrap();
            assert_eq!(tags.is_some(), !payload.is_empty());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn torn_or_invalid_log_is_preserved_and_transfer_replays_exactly_once() {
        let root = fixture();
        let source = Uuid::from_u128(1);
        let dest = Uuid::from_u128(2);
        let mut full = mc_nbt::Compound::new();
        full.put_str("Token", "unique");
        let item = mc_nbt::write_gzip_named("", &full).unwrap();
        let empty = mc_nbt::write_gzip_named("", &mc_nbt::Compound::new()).unwrap();
        let mut log = MAGIC.to_vec();
        for (id, bytes) in [(source, &empty), (dest, &item)] {
            log.push(0);
            log.extend_from_slice(id.as_bytes());
            field(&mut log, bytes).unwrap();
        }
        seal(&mut log);
        let path = root.join(FILE);
        // Power loss after replacing only the source.
        fswriter::replace_file(&path_for(&root, &source), None, &empty).unwrap();
        std::fs::write(&path, &log[..log.len()-1]).unwrap();
        assert!(recover(&root).is_err());
        assert!(path.exists() && !path_for(&root, &dest).exists());
        let mut invalid = log[..log.len()-32].to_vec();
        invalid.push(1);
        field(&mut invalid, b"dimensions/../../region").unwrap();
        seal(&mut invalid);
        std::fs::write(&path, invalid).unwrap();
        assert!(recover(&root).is_err());
        assert!(path.exists() && !path_for(&root, &dest).exists());
        for _ in 0..2 {
            std::fs::write(&path, &log).unwrap();
            recover(&root).unwrap();
            assert!(!path.exists());
            assert_eq!(std::fs::read(path_for(&root, &source)).unwrap(), empty);
            assert_eq!(std::fs::read(path_for(&root, &dest)).unwrap(), item);
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
