//! One background thread for file writes that must not wait for the disk on the tick thread.
//!
//! A write(2) on the tick thread waits for the page cache and the filesystem journal. On a loaded
//! disk a 2 KB write has a p50 of well under 1 ms and a tail of hundreds of milliseconds (measured,
//! 2026-11-05: 35 of 3000 small writes over 20 ms, worst 2.3 s), and the tick thread sat in
//! `folio_wait_bit` for 98 ms and 220 ms during walk-50 spikes. Jobs submitted here run on one
//! thread, in submission order, so they never overlap each other.
//!
//! Callers keep their semantics: a job is a write the caller used to make itself. A caller that
//! reads a file a queued job may still be writing calls [`settle_queued`] for that file first, and a shutdown path drains
//! before it exits. A job that panics is logged and the thread carries on, so one bad job never
//! stops every later write.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::Duration;

use crossbeam_channel::{bounded, unbounded, RecvTimeoutError, Sender};

type Job = Box<dyn FnOnce() + Send + 'static>;

enum Msg {
    Job(Job),
    /// Acknowledged once every job submitted before it has run.
    Drain(Sender<()>),
}

static TX: LazyLock<Sender<Msg>> = LazyLock::new(|| {
    let (tx, rx) = unbounded::<Msg>();
    std::thread::Builder::new()
        .name("fs-writer".into())
        .spawn(move || {
            beichen_profiler::register_current_thread("fs-writer");
            while let Ok(msg) = rx.recv() {
                match msg {
                    Msg::Job(job) => run_job(job),
                    Msg::Drain(ack) => {
                        let _ = ack.send(());
                    }
                }
            }
        })
        .expect("spawn the fs-writer thread");
    tx
});

/// Run one job. A panic in it is logged; the writer keeps running for every later job.
fn run_job(job: Job) {
    if let Err(msg) = beichen_fault::recoverable(job) {
        tracing::error!("fs-writer job panicked; the writer carries on: {msg}");
    }
    QUEUED_JOBS.fetch_sub(1, Ordering::Relaxed);
}

/// Jobs submitted and not yet run: the writer's backlog. [`drain_for`] reports it when a halt gives up waiting.
static QUEUED_JOBS: AtomicU64 = AtomicU64::new(0);

/// Jobs submitted and not yet run.
pub fn queued_jobs() -> u64 {
    QUEUED_JOBS.load(Ordering::Relaxed)
}

/// Run `job` on the writer thread, after every job submitted before it.
pub fn submit(job: impl FnOnce() + Send + 'static) {
    submit_on(&TX, Box::new(job));
}

fn submit_on(tx: &Sender<Msg>, job: Job) {
    QUEUED_JOBS.fetch_add(1, Ordering::Relaxed);
    if tx.send(Msg::Job(job)).is_err() {
        QUEUED_JOBS.fetch_sub(1, Ordering::Relaxed);
        tracing::error!("fs-writer is gone: a file write was dropped");
    }
}

/// Why a drain did not complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainError {
    /// The writer thread is gone; queued writes did not land.
    WriterDead,
    /// The queue did not empty within the bound.
    TimedOut,
}

impl std::fmt::Display for DrainError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DrainError::WriterDead => f.write_str("the fs-writer thread is gone"),
            DrainError::TimedOut => f.write_str("the fs-writer queue did not empty in time"),
        }
    }
}

/// Wait until every job submitted so far has run, with no time limit. For shutdown and `save-all flush`, where a write left
/// behind is lost data. Returns `false` (and logs an error) when the writer is gone, so the caller knows the queue did not land.
pub fn drain() -> bool {
    crate::checkpoint::publish_before_drain();
    match drain_on(&TX, None) {
        Ok(()) => true,
        Err(e) => {
            tracing::error!("fs-writer drain: {e}");
            false
        }
    }
}

/// [`drain`], waiting at most `timeout`. For a halt that cannot wait for the queue to empty: the jobs still queued when it gives up
/// are lost with the process, and [`queued_jobs`] counts them.
pub fn drain_for(timeout: Duration) -> Result<(), DrainError> {
    drain_on(&TX, Some(timeout))
}

fn drain_on(tx: &Sender<Msg>, timeout: Option<Duration>) -> Result<(), DrainError> {
    let (ack_tx, ack_rx) = bounded::<()>(1);
    tx.send(Msg::Drain(ack_tx)).map_err(|_| DrainError::WriterDead)?;
    match timeout {
        None => ack_rx.recv().map_err(|_| DrainError::WriterDead),
        Some(t) => ack_rx.recv_timeout(t).map_err(|e| match e {
            RecvTimeoutError::Timeout => DrainError::TimedOut,
            RecvTimeoutError::Disconnected => DrainError::WriterDead,
        }),
    }
}

/// A process-wide write sequence number, for callers that need to tell their own queued write from a newer one.
pub fn next_seq() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    SEQ.fetch_add(1, Ordering::Relaxed) + 1
}

/// Queue an atomic file replacement: write `<path>.tmp`, then rename it over `path`. The parent
/// directory is created in the job. Errors are logged by the job, as `what`.
pub fn write_atomic(path: PathBuf, bytes: Vec<u8>, what: &'static str) {
    write_atomic_then(path, bytes, what, |_| {});
}

/// [`write_atomic`], reporting the outcome once the job has run: `done(true)` when `path` holds `bytes`.
pub fn write_atomic_then(path: PathBuf, bytes: Vec<u8>, what: &'static str, done: impl FnOnce(bool) + Send + 'static) {
    submit(move || done(write_atomic_now(&path, &bytes, what)));
}

/// Replace `path` with `bytes`: write `<path>.tmp`, flush its data to the disk, rename it over `path`, then flush the directory
/// so the rename itself survives a power loss. Without the data flush, a crash can keep the rename and lose the data
/// (ext4/XFS delayed allocation), leaving a 0-byte file for the next boot to read.
pub(crate) fn write_atomic_now(path: &Path, bytes: &[u8], what: &'static str) -> bool {
    write_replacing(path, None, bytes, what)
}

/// [`write_atomic_now`], keeping the file it replaces: when `backup` is given and `path` exists, that file is first renamed to
/// `backup` (`Util.safeReplaceFile`, `Util`, the `.dat_old` rotation of `PlayerDataStorage.save`). A crash between
/// the two renames leaves `backup` holding the previous file, which the loader falls back to.
pub(crate) fn write_replacing(path: &Path, backup: Option<&Path>, bytes: &[u8], what: &'static str) -> bool {
    match replace_file(path, backup, bytes) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!("{what}: write {} failed: {e}", path.display());
            false
        }
    }
}

/// [`write_atomic_now`] with the error returned instead of logged, for a caller that answers its own caller (the plugin
/// storage writes, `storage.write-file`). Writes `<path>.tmp`, syncs it, keeps the file it replaces as `backup` when given
/// (`Util.safeReplaceFile`, `Util`, the `.dat_old` rotation of `PlayerDataStorage.save`), renames the new file
/// over `path`, then syncs the directory.
pub fn replace_file(path: &Path, backup: Option<&Path>, bytes: &[u8]) -> std::io::Result<()> {
    let dir = dir_of(path);
    std::fs::create_dir_all(dir)?;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    write_synced(&tmp, bytes)?;
    if let Some(backup) = backup {
        if path.is_file() {
            std::fs::rename(path, backup)?;
        }
    }
    std::fs::rename(&tmp, path)?;
    sync_dir(dir)
}

/// Create (or truncate) `tmp`, write `bytes`, and `sync_data` before returning, so the rename after it never runs ahead of the data.
fn write_synced(tmp: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::File::create(tmp)?;
    file.write_all(bytes)?;
    file.sync_data()
}

/// Flush `dir` so a rename into it is durable. Unix only: Windows cannot open a directory to `fsync` it, and NTFS journals renames itself.
#[cfg(unix)]
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}

/// The directory a file at `path` lives in: `.` for a bare name.
fn dir_of(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// Queue a whole-file write, replaced by rename exactly like [`write_atomic`]: a file is never truncated in place, so a kill
/// mid-write leaves the old file or the new one, never a torn one the next boot reads. Vanilla saves `level.dat` this way
/// (`LevelStorageSource`, `Util.safeReplaceFile` at `Util`).
pub fn write_file(path: PathBuf, bytes: Vec<u8>, what: &'static str) {
    write_file_then(path, bytes, what, |_| {});
}

/// [`write_file`], reporting the outcome once the job has run.
pub fn write_file_then(path: PathBuf, bytes: Vec<u8>, what: &'static str, done: impl FnOnce(bool) + Send + 'static) {
    submit(move || done(write_atomic_now(&path, &bytes, what)));
}

/// What is queued for each plain file, by path. An entry exists while any write or append to the path is queued; [`pending`]
/// answers reads from it, so a read never waits for the writer queue unless the queue holds appends whose bytes are not in memory.
static QUEUED: LazyLock<Mutex<rustc_hash::FxHashMap<PathBuf, Entry>>> =
    LazyLock::new(|| Mutex::new(rustc_hash::FxHashMap::default()));

/// The shared empty whole-file content, for the entry of an append that recreates a file a queued rename-away deleted.
static EMPTY_WHOLE: LazyLock<Arc<Vec<u8>>> = LazyLock::new(|| Arc::new(Vec::new()));

/// The queued writes to one path.
struct Entry {
    /// Sequence number of the last write or append queued to the path. The entry leaves [`QUEUED`] when that one lands.
    seq: u64,
    /// The whole file as the last queued whole write leaves it, with that write's sequence number. `None` once that write has landed
    /// or failed: the disk then holds the file, and [`pending`] answers [`Pending::Disk`] until the queue drains.
    whole: Option<(u64, Arc<Vec<u8>>)>,
    /// The appends queued after `whole`, in order. Only kept while `whole` is `Some`; they are read from memory with it.
    tails: Vec<Arc<Vec<u8>>>,
    /// A queued rename-away makes the file absent from reads before the job lands ([`Pending::Removed`]): the caller that
    /// queued it already sees its effect. Cleared by the next queued write or append, which recreates the file when it lands.
    absent: bool,
}

/// Held while a queued write takes its sequence number and joins the queue, so queue order and sequence order agree.
static SUBMIT_ORDER: Mutex<()> = Mutex::new(());

/// The highest sequence number whose queued write has run, with a condvar for [`settle_queued`]. The writer runs jobs in queue
/// order, so every queued write up to this number has run.
static LANDED: LazyLock<(Mutex<u64>, Condvar)> = LazyLock::new(|| (Mutex::new(0), Condvar::new()));

/// Most bytes the writer queue may hold, counting every queued write and append until it lands. A plugin write or append that
/// would take the queue past this runs on its caller instead (see [`queue_full`]), so a backlog cannot grow without bound.
pub const MAX_QUEUED_BYTES: u64 = 64 << 20;

/// Bytes queued and not yet landed, over every queued write and append.
static QUEUED_BYTES: AtomicU64 = AtomicU64::new(0);

/// Set once the queue-full warning has been logged; cleared when the queue drains (see [`queue_full`]).
static FULL_LOGGED: AtomicBool = AtomicBool::new(false);

/// The bytes queued and not yet landed.
pub fn queued_bytes() -> u64 {
    QUEUED_BYTES.load(Ordering::Relaxed)
}

/// Whether queueing `extra` more bytes would take the queue past `limit` (the server passes [`MAX_QUEUED_BYTES`]). A caller that gets
/// `true` does its write on its own thread instead. The first `true` of a backlog logs one warning; the next comes after the queue
/// has drained.
pub fn queue_full(extra: u64, limit: u64) -> bool {
    let full = queued_bytes().saturating_add(extra) > limit;
    if full && !FULL_LOGGED.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            queued_bytes = queued_bytes(),
            extra,
            limit,
            "fs-writer queue is full: plugin file writes now run on the tick thread until it drains"
        );
    }
    full
}

/// One queued write or append, owned by its job. [`Landing::finish`] (after the job ran), or dropping it unfinished (the job panicked,
/// or never ran because the writer is gone), ends it: its [`QUEUED`] bookkeeping is released, its sequence number is marked run, and
/// `done` gets the outcome, which is `false` unless the job finished the write.
struct Landing {
    path: PathBuf,
    /// A second path the same job answers for: a queued rename's source. Its entry is released with `path`'s, by the same sequence number.
    second: Option<PathBuf>,
    seq: u64,
    /// Bytes the job holds, released from [`QUEUED_BYTES`] when it ends.
    bytes: u64,
    landed: bool,
    done: Option<Box<dyn FnOnce(bool) + Send>>,
}

impl Landing {
    /// Record the job's outcome; the job ends when this value drops at the end of the call.
    fn finish(mut self, landed: bool) {
        self.landed = landed;
    }
}

impl Drop for Landing {
    fn drop(&mut self) {
        {
            let mut map = QUEUED.lock().unwrap_or_else(|e| e.into_inner());
            if map.get(&self.path).is_some_and(|e| e.seq == self.seq) {
                map.remove(&self.path);
            } else if let Some(entry) = map.get_mut(&self.path) {
                // A later write or append is still queued. A whole write this entry holds has run: the disk holds the file now,
                // or never got it, so reads settle and read the disk from here on.
                if entry.whole.as_ref().is_some_and(|(s, _)| *s == self.seq) {
                    entry.whole = None;
                    entry.tails.clear();
                }
            }
            if let Some(second) = &self.second {
                if map.get(second).is_some_and(|e| e.seq == self.seq) {
                    map.remove(second);
                }
            }
        }
        QUEUED_BYTES.fetch_sub(self.bytes, Ordering::Relaxed);
        if queued_bytes() == 0 {
            FULL_LOGGED.store(false, Ordering::Relaxed);
        }
        // `done` runs before the sequence number is marked run, so a `settle_queued` that returns has also recorded the outcome.
        if let Some(done) = self.done.take() {
            done(self.landed);
        }
        {
            let (last, cv) = &*LANDED;
            let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
            if *last < self.seq {
                *last = self.seq;
                cv.notify_all();
            }
        }
    }
}

/// Queue a whole-file replacement (`replace_file`: write `<path>.tmp`, sync it, rename it over `path`) on the writer thread. The caller
/// does not wait for the sync or the rename. Writes and appends to one path land in the order they were queued, so the last one queued
/// is the one left on disk. The bytes stay in memory for [`pending`] until the write lands. `done` gets `true` once the disk holds the
/// bytes and `false` when the write failed (the writer logs the error). The write's entry leaves [`pending`] before `done` runs.
pub fn write_queued_then(path: PathBuf, bytes: Vec<u8>, what: &'static str, done: impl FnOnce(bool) + Send + 'static) {
    write_queued_if_then(path, bytes, what, || true, done);
}

/// As `write_queued_then`, but test the dependencies on the writer, after the
/// preceding jobs have reported their outcomes. A declined write is a failed
/// landing, including for the pending-read view and the outcome callback.
pub fn write_queued_if_then(
    path: PathBuf,
    bytes: Vec<u8>,
    what: &'static str,
    ready: impl FnOnce() -> bool + Send + 'static,
    done: impl FnOnce(bool) + Send + 'static,
) {
    let len = bytes.len() as u64;
    let bytes = Arc::new(bytes);
    let _order = SUBMIT_ORDER.lock().unwrap_or_else(|e| e.into_inner());
    let seq = next_seq();
    QUEUED.lock().unwrap_or_else(|e| e.into_inner()).insert(
        path.clone(),
        Entry { seq, whole: Some((seq, Arc::clone(&bytes))), tails: Vec::new(), absent: false },
    );
    QUEUED_BYTES.fetch_add(len, Ordering::Relaxed);
    let landing = Landing { path, second: None, seq, bytes: len, landed: false, done: Some(Box::new(done)) };
    submit(move || {
        let landed = ready() && write_atomic_now(&landing.path, &bytes, what);
        landing.finish(landed);
    });
}

/// Queue a whole-file write with no outcome to report (see [`write_queued_then`]).
pub fn write_queued(path: PathBuf, bytes: Vec<u8>, what: &'static str) {
    write_queued_then(path, bytes, what, |_| {});
}

/// Queue an append of `bytes` to `path` on the writer thread, in order with the writes to `path`: the job creates the file and its parent
/// directories, as [`append_file`] does. A read of the path sees the append from memory while the whole file is still queued (see
/// [`pending`]); otherwise it waits for the path's queued writes. `done` gets `true` once the append landed. A failed append is logged by
/// the writer, and its bytes leave the read path.
pub fn append_queued_then(path: PathBuf, bytes: Vec<u8>, what: &'static str, done: impl FnOnce(bool) + Send + 'static) {
    append_queued_with_sync(path, bytes, what, false, done);
}

/// A journal replacing an older generation must persist even the appended
/// tail and the new directory entry before allowing recovery data to retire.
pub fn append_queued_with_sync(
    path: PathBuf,
    bytes: Vec<u8>,
    what: &'static str,
    durable: bool,
    done: impl FnOnce(bool) + Send + 'static,
) {
    let len = bytes.len() as u64;
    let bytes = Arc::new(bytes);
    let _order = SUBMIT_ORDER.lock().unwrap_or_else(|e| e.into_inner());
    let seq = next_seq();
    {
        let mut map = QUEUED.lock().unwrap_or_else(|e| e.into_inner());
        match map.get_mut(&path) {
            Some(entry) => {
                entry.seq = seq;
                if entry.absent {
                    // Appending to a file a queued rename-away deletes recreates it when the append lands,
                    // so its content starts empty and these bytes are the whole file as far as memory can tell.
                    entry.whole = Some((seq, Arc::clone(&EMPTY_WHOLE)));
                    entry.tails.clear();
                    entry.absent = false;
                }
                if entry.whole.is_some() {
                    entry.tails.push(Arc::clone(&bytes));
                }
            }
            None => {
                map.insert(path.clone(), Entry { seq, whole: None, tails: Vec::new(), absent: false });
            }
        }
    }
    QUEUED_BYTES.fetch_add(len, Ordering::Relaxed);
    let landing = Landing { path, second: None, seq, bytes: len, landed: false, done: Some(Box::new(done)) };
    submit(move || {
        let landed = match append_with_sync(&landing.path, &bytes, durable) {
            Ok(()) => true,
            Err(e) => {
                tracing::error!("{what}: append to {} failed: {e}", landing.path.display());
                false
            }
        };
        landing.finish(landed);
    });
}

/// Append `bytes` to `path`, creating the file and any missing parent directories. The queued append and the back-pressure fallback
/// (the plugin's append on the caller, when [`queue_full`]) both use it.
pub fn append_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    append_with_sync(path, bytes, false)
}

fn append_with_sync(path: &Path, bytes: &[u8], durable: bool) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    std::io::Write::write_all(&mut file, bytes)?;
    if durable {
        file.sync_data()?;
        sync_dir(dir_of(path))?;
    }
    Ok(())
}

/// Remove `path` durably, for a caller that has settled the path's queued jobs ([`settle_queued`]): the unlink and the directory flush
/// run on the calling thread, so the file is gone from the disk when this returns. An absent file is already removed, which is `Ok`.
pub fn remove_file_durable(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => sync_dir(dir_of(path)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Flush the directory a rename lands in, and the one it moves out of when that is another directory.
fn sync_rename(from: &Path, to: &Path) -> std::io::Result<()> {
    sync_dir(dir_of(to))?;
    if dir_of(from) != dir_of(to) {
        sync_dir(dir_of(from))?;
    }
    Ok(())
}

/// Queue a rename of `from` to `to` on the writer thread, in FIFO order with both paths' other jobs: writes and appends queued to
/// `from` before it land first, so the moved file holds them, and jobs queued to `to` before it are overwritten as they were by the
/// synchronous rename. `to` reads the moved content from the moment this returns — from memory while `from`'s queued bytes are in
/// memory, else after the rename job itself (and only that job) has run; `from` reads absent. `done` gets `true` once the rename
/// landed (both directories flushed) and `false` when it failed. No wait on the caller.
pub fn rename_queued_then(from: PathBuf, to: PathBuf, what: &'static str, done: impl FnOnce(bool) + Send + 'static) {
    let _order = SUBMIT_ORDER.lock().unwrap_or_else(|e| e.into_inner());
    let seq = next_seq();
    {
        let mut map = QUEUED.lock().unwrap_or_else(|e| e.into_inner());
        // The content that moves: `from`'s in-memory whole and tails when it has them. A `from` whose appends are not all in memory
        // (or a `from` nothing is queued for) moves disk content, so `to` reads from the disk after the rename job.
        let moved = map.get(&from).and_then(|e| e.whole.as_ref().map(|(_, w)| (Arc::clone(w), e.tails.clone())));
        let (whole, tails, absent) = match moved {
            Some((w, t)) => (Some((seq, w)), t, false),
            None => (None, Vec::new(), false),
        };
        if let Some(entry) = map.get_mut(&from) {
            entry.seq = seq;
            entry.whole = None;
            entry.tails.clear();
            entry.absent = true;
        } else {
            map.insert(from.clone(), Entry { seq, whole: None, tails: Vec::new(), absent: true });
        }
        map.insert(to.clone(), Entry { seq, whole, tails, absent });
    }
    let run_at = (from.clone(), to.clone());
    let landing = Landing { path: to, second: Some(from), seq, bytes: 0, landed: false, done: Some(Box::new(done)) };
    submit(move || {
        let renamed = std::fs::rename(&run_at.0, &run_at.1).and_then(|()| sync_rename(&run_at.0, &run_at.1));
        let landed = match renamed {
            Ok(()) => true,
            Err(e) => {
                tracing::error!("{what}: renaming {} to {} failed: {e}", run_at.0.display(), run_at.1.display());
                false
            }
        };
        landing.finish(landed);
    });
}

/// Queue a plain text file write (`write_file`) and remember the text for [`read_text`] until it lands.
pub fn write_text_file(path: PathBuf, text: String, what: &'static str) {
    write_queued(path, text.into_bytes(), what);
}

/// What the queued writes to one path leave the file holding, as far as this process can tell without reading the disk.
pub enum Pending {
    /// The last queued whole write and the appends queued after it: the file's bytes, all in memory, in order.
    Memory { whole: Arc<Vec<u8>>, tails: Vec<Arc<Vec<u8>>> },
    /// Appends whose bytes the disk does not hold yet and that are not all in memory. Settle the path ([`settle_queued`]) before reading.
    Disk,
    /// A queued rename-away: the file reads absent even though the rename may not have reached the disk yet.
    Removed,
}

impl Pending {
    /// The file's bytes for [`Pending::Memory`]; `None` for [`Pending::Disk`] and [`Pending::Removed`].
    pub fn bytes(&self) -> Option<Vec<u8>> {
        match self {
            Pending::Memory { whole, tails } => {
                let mut out = Vec::with_capacity(whole.len() + tails.iter().map(|t| t.len()).sum::<usize>());
                out.extend_from_slice(whole);
                for tail in tails {
                    out.extend_from_slice(tail);
                }
                Some(out)
            }
            Pending::Disk | Pending::Removed => None,
        }
    }
}

/// What is queued for `path`, or `None` when nothing is. Reads go through this first, so a read never waits for the writer queue
/// when the queued bytes are in memory.
pub fn pending(path: &Path) -> Option<Pending> {
    let map = QUEUED.lock().unwrap_or_else(|e| e.into_inner());
    let entry = map.get(path)?;
    Some(if entry.absent && entry.whole.is_none() {
        Pending::Removed
    } else {
        match &entry.whole {
            Some((_, whole)) => Pending::Memory { whole: Arc::clone(whole), tails: entry.tails.clone() },
            None => Pending::Disk,
        }
    })
}

/// Whether a queued write or append to `path` has not landed yet.
pub fn is_queued(path: &Path) -> bool {
    QUEUED.lock().unwrap_or_else(|e| e.into_inner()).contains_key(path)
}

/// Wait until the last queued write or append to `path` has run, so a synchronous file operation on it sees the bytes queued for it. A
/// write queued after it, to any path, is not waited for. Returns at once when nothing is queued for `path`.
pub fn settle_queued(path: &Path) {
    let seq = QUEUED.lock().unwrap_or_else(|e| e.into_inner()).get(path).map(|e| e.seq);
    let Some(seq) = seq else { return };
    let (last, cv) = &*LANDED;
    let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
    while *last < seq {
        last = cv.wait(last).unwrap_or_else(|e| e.into_inner());
    }
}

/// The content of `path` once its queued writes land: from memory when [`pending`] holds the whole file, else the disk, after the
/// path's queued writes have run.
pub fn read_text(path: &Path) -> std::io::Result<String> {
    let bytes = match pending(path) {
        None => std::fs::read(path)?,
        Some(Pending::Removed) => {
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "a queued rename-away moved the file"));
        }
        Some(queued) => match queued.bytes() {
            Some(bytes) => bytes,
            None => {
                settle_queued(path);
                std::fs::read(path)?
            }
        },
    };
    String::from_utf8(bytes).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("fswriter-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// `save-all flush` and shutdown rely on this: after `drain`, every write queued before it is on disk.
    #[test]
    fn drain_waits_for_every_queued_write() {
        let dir = scratch("drain");
        for i in 0..50u8 {
            write_file(dir.join(format!("f{i}")), vec![i; 4096], "test");
        }
        assert!(drain());
        for i in 0..50u8 {
            assert_eq!(std::fs::read(dir.join(format!("f{i}"))).unwrap(), vec![i; 4096]);
        }
    }

    /// Writes to one path run in submission order, so the last queued value is the one left on disk.
    #[test]
    fn writes_to_one_path_land_in_submission_order() {
        let dir = scratch("order");
        for i in 0..20u32 {
            write_atomic(dir.join("x.dat"), i.to_string().into_bytes(), "test");
        }
        drain();
        assert_eq!(std::fs::read_to_string(dir.join("x.dat")).unwrap(), "19");
    }

    #[test]
    fn atomic_write_leaves_no_temp_file() {
        let dir = scratch("atomic");
        write_atomic(dir.join("y.dat"), b"payload".to_vec(), "test");
        drain();
        assert_eq!(std::fs::read(dir.join("y.dat")).unwrap(), b"payload");
        assert!(!dir.join("y.dat.tmp").exists());
    }

    /// The durable replace overwrites an existing file in full and leaves no temp file behind.
    #[test]
    fn atomic_write_replaces_an_existing_file_in_full() {
        let dir = scratch("replace");
        let path = dir.join("level.dat");
        assert!(write_atomic_now(&path, &[7u8; 4096], "test"));
        assert!(write_atomic_now(&path, b"short", "test"));
        assert_eq!(std::fs::read(&path).unwrap(), b"short", "the new file replaces the old one entirely");
        assert!(!dir.join("level.dat.tmp").exists());
    }

    /// M1: a panicking job is logged and the writer runs the next job, so the write after it still lands and `drain` still answers.
    #[test]
    fn a_panicking_job_does_not_stop_the_writer() {
        let dir = scratch("panic");
        submit(|| panic!("a bad job"));
        write_file(dir.join("after.txt"), b"still written".to_vec(), "test");
        assert!(drain(), "the writer answers a drain after a panic");
        assert_eq!(std::fs::read(dir.join("after.txt")).unwrap(), b"still written");
    }

    /// M1: `drain` reports a dead writer instead of returning as if the queue were empty.
    #[test]
    fn drain_reports_a_dead_writer() {
        let (tx, rx) = unbounded::<Msg>();
        drop(rx);
        assert_eq!(drain_on(&tx, None), Err(DrainError::WriterDead));
        assert_eq!(drain_on(&tx, Some(Duration::from_millis(5))), Err(DrainError::WriterDead));
    }

    /// M2: the unbounded drain waits for a slow job past any short bound, and the bounded one reports its timeout.
    #[test]
    fn unbounded_drain_waits_past_a_bound_that_times_out() {
        let (tx, rx) = unbounded::<Msg>();
        let worker = std::thread::spawn(move || {
            while let Ok(msg) = rx.recv() {
                match msg {
                    Msg::Job(job) => run_job(job),
                    Msg::Drain(ack) => {
                        let _ = ack.send(());
                    }
                }
            }
        });
        submit_on(&tx, Box::new(|| std::thread::sleep(Duration::from_millis(300))));
        assert_eq!(drain_on(&tx, Some(Duration::from_millis(20))), Err(DrainError::TimedOut));
        assert_eq!(drain_on(&tx, None), Ok(()), "the unbounded drain waits for the slow job");
        drop(tx);
        worker.join().unwrap();
    }

    /// L4: a write that landed no longer holds its text in memory, and the disk answers. A failed write leaves the cache too (M1):
    /// a read sees what the disk holds, never bytes that did not land.
    #[test]
    fn text_cache_forgets_a_landed_or_failed_write() {
        let dir = scratch("textcache");
        let landed = dir.join("landed.json");
        write_text_file(landed.clone(), "{\"a\":1}".into(), "test");
        assert!(drain());
        assert!(!QUEUED.lock().unwrap().contains_key(&landed), "a landed write leaves the cache");
        assert_eq!(read_text(&landed).unwrap(), "{\"a\":1}", "the disk answers");

        // A regular file where the directory should be: the write cannot land.
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"not a dir").unwrap();
        let failed = blocker.join("failed.json");
        write_text_file(failed.clone(), "lost".into(), "test");
        assert!(drain());
        assert!(!is_queued(&failed), "a failed write leaves the queue");
        assert!(read_text(&failed).is_err(), "the disk answers: nothing landed there");
    }

    /// M1: a queued write that fails leaves the queue at once and reports the failure to its `done`.
    #[test]
    fn a_failed_queued_write_reports_its_failure() {
        let dir = scratch("reports");
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"not a dir").unwrap();
        let target = blocker.join("x.dat");
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        write_queued_then(target.clone(), b"lost".to_vec(), "test", move |landed| {
            let _ = tx.send(landed);
        });
        assert!(drain());
        assert_eq!(rx.try_recv(), Ok(false), "the failure is reported to the caller");
        assert!(!is_queued(&target));
    }

    /// M3: `settle_queued` waits for the last queued write to its path, not for a slow job queued after it.
    #[test]
    fn settle_waits_for_its_own_write_and_not_a_later_slow_job() {
        use std::sync::atomic::AtomicBool;
        let dir = scratch("settle");
        let mine = dir.join("mine.dat");
        write_queued(mine.clone(), b"mine".to_vec(), "test");
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let slow_ran = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&slow_ran);
        submit(move || {
            let _ = gate.recv_timeout(Duration::from_secs(10));
            flag.store(true, Ordering::SeqCst);
        });
        settle_queued(&mine);
        let slow_ran_during_settle = slow_ran.load(Ordering::SeqCst);
        let _ = release.send(());
        assert!(drain());
        assert!(!slow_ran_during_settle, "settle returned without waiting for the later job");
        assert_eq!(std::fs::read(&mine).unwrap(), b"mine");
    }

    /// M3: a queued rename-away and a queued rename take effect in the read view before the writer runs them: the moved-away file reads
    /// absent, the renamed file reads its content at the new name and absent at the old one, while the disk is untouched. When the
    /// writer runs, the disk matches the view.
    #[test]
    fn queued_rename_shapes_the_view_before_it_lands() {
        let dir = scratch("rmview");
        let old = dir.join("old.txt");
        write_queued(old.clone(), b"content".to_vec(), "test");
        assert!(drain());
        let (release, gate) = std::sync::mpsc::channel::<()>();
        submit(move || {
            let _ = gate.recv_timeout(Duration::from_secs(10));
        });
        let new = dir.join("new.txt");
        append_queued_then(old.clone(), b"+more".to_vec(), "test", |_| {});
        rename_queued_then(old.clone(), new.clone(), "test", |_| {});
        // The rename target reads the whole file: `old`'s whole write had landed, so its appends are not all in memory,
        // and the read would settle for the rename job itself.
        assert!(matches!(pending(&old), Some(Pending::Removed)));
        assert!(read_text(&old).is_err(), "the renamed-away file reads absent");
        assert!(old.exists(), "the disk still holds the file: the writer is held");
        let _ = release.send(());
        assert!(drain());
        assert!(!old.exists());
        assert_eq!(std::fs::read(&new).unwrap(), b"content+more");
    }

    /// M3: reads of a rename target whose content is all in memory answer without waiting for the writer.
    #[test]
    fn a_rename_target_with_queued_bytes_reads_from_memory() {
        let dir = scratch("memrename");
        let (release, gate) = std::sync::mpsc::channel::<()>();
        submit(move || {
            let _ = gate.recv_timeout(Duration::from_secs(10));
        });
        let from = dir.join("part.txt");
        write_queued(from.clone(), b"w".to_vec(), "test");
        append_queued_then(from.clone(), b"+a".to_vec(), "test", |_| {});
        let to = dir.join("final.txt");
        rename_queued_then(from.clone(), to.clone(), "test", |_| {});
        let t0 = std::time::Instant::now();
        let read = read_text(&to);
        let waited = t0.elapsed();
        let _ = release.send(());
        assert!(drain());
        assert_eq!(read.unwrap(), "w+a", "the moved content reads from memory");
        assert!(waited < Duration::from_secs(5), "the read waited {waited:?} for the writer");
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "w+a");
    }

    /// M3: an append queued after a rename away recreates the file, and its bytes are the whole content — in memory before the jobs
    /// land, on the disk after them. Ordering write → append → rename away → append on one path lands right.
    #[test]
    fn an_append_after_a_rename_away_recreates_the_file() {
        let dir = scratch("recreate");
        let path = dir.join("x.txt");
        write_queued(path.clone(), b"first".to_vec(), "test");
        append_queued_then(path.clone(), b"+a".to_vec(), "test", |_| {});
        rename_queued_then(path.clone(), dir.join("away.txt"), "test", |_| {});
        append_queued_then(path.clone(), b"second".to_vec(), "test", |_| {});
        assert_eq!(read_text(&path).unwrap(), "second", "the recreated file reads the bytes after the remove");
        assert!(drain());
        assert_eq!(std::fs::read(&path).unwrap(), b"second", "the rename away takes the earlier writes with it, not the later append");
    }

    /// M3: while the writer is held behind a slow job, the disk holds a prefix of the queued operations and nothing later —
    /// the state a crash mid-queue leaves. Once released, everything lands in order.
    #[test]
    fn a_held_writer_leaves_a_prefix_of_the_queue_on_disk() {
        let dir = scratch("prefix");
        let path = dir.join("p.txt");
        write_queued(path.clone(), b"one".to_vec(), "test");
        assert!(drain(), "the first op is on disk: it is the prefix");
        let (release, gate) = std::sync::mpsc::channel::<()>();
        submit(move || {
            let _ = gate.recv_timeout(Duration::from_secs(10));
        });
        append_queued_then(path.clone(), b"+two".to_vec(), "test", |_| {});
        rename_queued_then(path.clone(), dir.join("away.txt"), "test", |_| {});
        write_queued(dir.join("later.txt"), b"later".to_vec(), "test");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"one",
            "a crash here leaves the prefix: the append, the remove and the later write have not run"
        );
        assert!(!dir.join("later.txt").exists());
        let _ = release.send(());
        assert!(drain());
        assert!(!path.exists(), "the rename away wins over the write and the append before it");
        assert_eq!(std::fs::read(dir.join("later.txt")).unwrap(), b"later");
    }

    /// C1: `remove_file_durable` has unlinked the file when it returns, and an absent file is already removed.
    #[test]
    fn remove_file_durable_unlinks_before_it_returns() {
        let dir = scratch("unlink");
        let path = dir.join("saves.yml");
        std::fs::write(&path, b"finished").unwrap();
        remove_file_durable(&path).unwrap();
        assert!(matches!(std::fs::metadata(&path), Err(e) if e.kind() == std::io::ErrorKind::NotFound));
        remove_file_durable(&path).expect("an absent file is already removed");
    }

    /// M5: `drain_for` gives up at its bound, and `queued_jobs` counts the job it left behind. Other tests share the writer, so the count is a lower bound.
    #[test]
    fn drain_for_gives_up_at_its_bound_and_counts_the_queue() {
        let (release, gate) = std::sync::mpsc::channel::<()>();
        submit(move || {
            let _ = gate.recv_timeout(Duration::from_secs(10));
        });
        assert_eq!(drain_for(Duration::from_millis(20)), Err(DrainError::TimedOut));
        assert!(queued_jobs() >= 1, "the held job is still queued");
        let _ = release.send(());
        assert!(drain());
    }
}
