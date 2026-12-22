//! `mc-nbt`: Minecraft NBT codec for MC 26.3 (protocol 777).
//!
//! Ported from vanilla `net.minecraft.nbt` (see `vanilla-reference`):
//! - [`binary`](crate::binary) — big-endian binary codec with Java modified-UTF-8
//!   strings ([`DataInput.readUTF`](https://docs.oracle.com/en/java/javase/21/docs/api/java.base/java/io/DataInput.html)
//!   semantics), the named-root file form ([`NbtIo.read`]/`write`) and the nameless
//!   network form ([`NbtIo.readAnyTag`]/`writeAnyTag`), plus gzip/zlib helpers for
//!   `level.dat` and Anvil region chunks, and a [`Accounter`] port of
//!   `NbtAccounter` (512 depth cap + byte quota).
//! - [`snbt`](crate::snbt) — string NBT parser/formatter ported from the 26.1
//!   packrat grammar (`SnbtGrammar`/`TagParser`) and `StringTagVisitor`.
//! - [`json_to_nbt`](crate::json_to_nbt) — `JsonOps → NbtOps` (`Dynamic.convert`)
//!   semantics used when JSON text components become NBT on the wire.

pub mod binary;
pub mod compare;
pub mod json;
pub mod mutf8;
pub mod path;
pub mod snbt;

pub use binary::{
    read_gzip_named, read_named, read_network, read_network_limited, read_zlib_named,
    write_gzip_named, write_named, write_network, write_zlib_named, Accounter, Cursor, Error,
};
pub use json::{json_to_nbt, nbt_to_json};

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Condvar, Mutex, OnceLock};

use indexmap::IndexMap;

/// Stack size of every thread that decodes NBT, SNBT or protocol data from
/// network, plugin or on-disk input: the tokio runtime (workers and blocking
/// pool), the tick thread and the chunk IO workers. 16 MiB is virtual address
/// space, committed only as touched. Recursion caps (`snbt`'s `MAX_DEPTH`,
/// `Accounter::MAX_DEPTH`, the protocol's nesting caps) are sized against it.
pub const DECODE_THREAD_STACK: usize = 16 * 1024 * 1024;

thread_local! {
    /// `true` exclusively on the persistent decode worker thread so nested
    /// calls execute inline without deadlocking on `DecodeWorker::caller_lock`.
    static ON_DECODE_STACK: Cell<bool> = const { Cell::new(false) };
}

type DecodeJobFn = unsafe fn(*mut ());

struct DecodeSlot {
    /// Pending/in-flight job pointer pair `(trampoline, &raw mut JobData)`.
    /// Cleared to `None` by the worker once execution has completed and the
    /// result/panic has been stored back into the caller's stack frame.
    job: Option<(DecodeJobFn, *mut ())>,
}

// SAFETY: `DecodeSlot` is only accessed while holding `WorkerState::slot` and
// callers are serialized by `DecodeWorker::caller_lock`. The caller blocks
// until `job` is reset to `None`, guaranteeing the stack-local `JobData`
// pointer remains valid and uniquely accessed by the worker while `job` is set.
unsafe impl Send for DecodeSlot {}

struct WorkerState {
    slot: Mutex<DecodeSlot>,
    worker_cv: Condvar,
    caller_cv: Condvar,
}

struct DecodeWorker {
    /// Serializes concurrent callers so at most one job occupies `state`.
    caller_lock: Mutex<()>,
    state: &'static WorkerState,
}

static DECODE_WORKER: OnceLock<DecodeWorker> = OnceLock::new();

fn decode_worker() -> &'static DecodeWorker {
    DECODE_WORKER.get_or_init(|| {
        let state: &'static WorkerState = Box::leak(Box::new(WorkerState {
            slot: Mutex::new(DecodeSlot { job: None }),
            worker_cv: Condvar::new(),
            caller_cv: Condvar::new(),
        }));
        // Deliberately detach the JoinHandle (no TLS destructor join, which
        // would risk a Windows loader-lock deadlock during process teardown).
        std::thread::Builder::new()
            .name("mc-nbt-decode".into())
            .stack_size(DECODE_THREAD_STACK)
            .spawn(move || decode_worker_loop(state))
            .expect("spawn mc-nbt decode worker");
        DecodeWorker {
            caller_lock: Mutex::new(()),
            state,
        }
    })
}

fn decode_worker_loop(state: &'static WorkerState) {
    ON_DECODE_STACK.with(|flag| flag.set(true));
    let mut guard = state.slot.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        while guard.job.is_none() {
            guard = state.worker_cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        let (func, ptr) = guard.job.expect("checked Some");
        drop(guard);
        // SAFETY: the caller holds `caller_lock` and remains blocked on
        // `caller_cv` until `job` is cleared back to `None`.
        unsafe { func(ptr) };
        guard = state.slot.lock().unwrap_or_else(|e| e.into_inner());
        guard.job = None;
        state.caller_cv.notify_one();
    }
}

struct JobData<F, T> {
    f: Option<F>,
    result: Option<std::thread::Result<T>>,
}

unsafe fn run_decode_job<F, T>(ptr: *mut ())
where
    F: FnOnce() -> T + Send,
    T: Send,
{
    // SAFETY: `ptr` points to the caller's live stack-local `JobData<F, T>`,
    // exclusively borrowed by the worker for the duration of this call.
    let data = unsafe { &mut *ptr.cast::<JobData<F, T>>() };
    let f = data.f.take().expect("decode job invoked once");
    data.result = Some(catch_unwind(AssertUnwindSafe(f)));
}

fn dispatch_scoped<'a, F, T>(f: F) -> T
where
    F: FnOnce() -> T + Send + 'a,
    T: Send,
{
    if ON_DECODE_STACK.with(Cell::get) {
        return f();
    }

    let worker = decode_worker();
    let mut data = JobData {
        f: Some(f),
        result: None,
    };

    let result = {
        let _caller = worker.caller_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut guard = worker.state.slot.lock().unwrap_or_else(|e| e.into_inner());
        debug_assert!(guard.job.is_none());
        guard.job = Some((run_decode_job::<F, T>, (&raw mut data).cast::<()>()));
        worker.state.worker_cv.notify_one();
        while guard.job.is_some() {
            guard = worker.state.caller_cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        drop(guard);
        // `_caller` drops at the end of this block before any panic unwinds.
        data.result.take().expect("decode worker completed without result")
    };

    match result {
        Ok(val) => val,
        Err(payload) => resume_unwind(payload),
    }
}

/// Run `f` synchronously on a lazy persistent worker thread with
/// [`DECODE_THREAD_STACK`], allowing `f` to borrow non-`'static` data (such as
/// `&[u8]` fuzz inputs) without cloning.
///
/// Nested calls from inside the decode worker execute inline without
/// deadlocking. Panics inside `f` are caught on the worker and resumed on the
/// calling thread so the worker stays healthy across panicking tests (under
/// `panic=abort`, such as `cargo-fuzz`, panics abort immediately as expected).
pub fn run_on_decode_stack_scoped<'a, T: Send>(f: impl FnOnce() -> T + Send + 'a) -> T {
    dispatch_scoped(f)
}

/// Run `f` on the persistent [`DECODE_THREAD_STACK`] worker thread. Tests use
/// it to check a decoder at its depth cap on the stack the server gives its
/// decode threads.
pub fn run_on_decode_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    run_on_decode_stack_scoped(f)
}

/// NBT tag ids, in vanilla order (`TagTypes.TYPES`, `TagTypes`).
pub mod tag_id {
    pub const END: u8 = 0;
    pub const BYTE: u8 = 1;
    pub const SHORT: u8 = 2;
    pub const INT: u8 = 3;
    pub const LONG: u8 = 4;
    pub const FLOAT: u8 = 5;
    pub const DOUBLE: u8 = 6;
    pub const BYTE_ARRAY: u8 = 7;
    pub const STRING: u8 = 8;
    pub const LIST: u8 = 9;
    pub const COMPOUND: u8 = 10;
    pub const INT_ARRAY: u8 = 11;
    pub const LONG_ARRAY: u8 = 12;
}

/// A single NBT tag payload. Mirrors vanilla's `net.minecraft.nbt.Tag` hierarchy.
///
/// `End` is kept as a real variant: on the network (`NbtIo.readAnyTag`, used by
/// `FriendlyByteBuf.readNbt`) a lone `0` byte is a legal "null tag", and on disk it
/// terminates compound entries.
#[derive(Clone, Debug, PartialEq)]
pub enum Tag {
    /// `TAG_End` (id 0). Never written as a named payload; on the wire it is the
    /// single byte `0x00`.
    End,
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    /// `TAG_Byte_Array`; signed bytes like Java `byte[]`.
    ByteArray(Vec<i8>),
    String(String),
    /// `TAG_List`. Elements do **not** have to share a type: since ~1.21.5
    /// vanilla `ListTag` tolerates heterogeneous lists by writing non-compound
    /// elements wrapped in `{"": <value>}` when element ids differ, and unwraps
    /// those on read (`ListTag.wrapIfNeeded`/`tryUnwrap`). The codec in
    /// [`binary`] ports both directions.
    List(List),
    Compound(Compound),
    IntArray(Vec<i32>),
    LongArray(Vec<i64>),
}

impl Tag {
    /// Vanilla tag id (`tag.getId()`).
    pub fn id(&self) -> u8 {
        match self {
            Tag::End => tag_id::END,
            Tag::Byte(_) => tag_id::BYTE,
            Tag::Short(_) => tag_id::SHORT,
            Tag::Int(_) => tag_id::INT,
            Tag::Long(_) => tag_id::LONG,
            Tag::Float(_) => tag_id::FLOAT,
            Tag::Double(_) => tag_id::DOUBLE,
            Tag::ByteArray(_) => tag_id::BYTE_ARRAY,
            Tag::String(_) => tag_id::STRING,
            Tag::List(_) => tag_id::LIST,
            Tag::Compound(_) => tag_id::COMPOUND,
            Tag::IntArray(_) => tag_id::INT_ARRAY,
            Tag::LongArray(_) => tag_id::LONG_ARRAY,
        }
    }

    /// Vanilla pretty name (`TagType.getPrettyName`), e.g. `TAG_Compound`.
    pub fn type_name(&self) -> &'static str {
        match self {
            Tag::End => "TAG_End",
            Tag::Byte(_) => "TAG_Byte",
            Tag::Short(_) => "TAG_Short",
            Tag::Int(_) => "TAG_Int",
            Tag::Long(_) => "TAG_Long",
            Tag::Float(_) => "TAG_Float",
            Tag::Double(_) => "TAG_Double",
            Tag::ByteArray(_) => "TAG_Byte_Array",
            Tag::String(_) => "TAG_String",
            Tag::List(_) => "TAG_List",
            Tag::Compound(_) => "TAG_Compound",
            Tag::IntArray(_) => "TAG_Int_Array",
            Tag::LongArray(_) => "TAG_Long_Array",
        }
    }

    /// Numeric value as `f64` for the primitive number tags (`NumericTag.asNumber`).
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Tag::Byte(v) => Some(*v as f64),
            Tag::Short(v) => Some(*v as f64),
            Tag::Int(v) => Some(*v as f64),
            Tag::Long(v) => Some(*v as f64),
            Tag::Float(v) => Some(*v as f64),
            Tag::Double(v) => Some(*v),
            _ => None,
        }
    }

    /// `true` for `Byte`/`Short`/`Int`/`Long`/`Float`/`Double` (`tag instanceof NumericTag`).
    pub fn is_numeric(&self) -> bool {
        self.as_f64().is_some()
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Tag::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_compound(&self) -> Option<&Compound> {
        match self {
            Tag::Compound(c) => Some(c),
            _ => None,
        }
    }

    pub fn as_compound_mut(&mut self) -> Option<&mut Compound> {
        match self {
            Tag::Compound(c) => Some(c),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&List> {
        match self {
            Tag::List(l) => Some(l),
            _ => None,
        }
    }

    pub fn as_list_mut(&mut self) -> Option<&mut List> {
        match self {
            Tag::List(l) => Some(l),
            _ => None,
        }
    }

    /// Compact SNBT (`tag.toString()` → `StringTagVisitor`). Alias for
    /// [`snbt::to_snbt`].
    pub fn to_snbt(&self) -> String {
        snbt::to_snbt(self)
    }
}

macro_rules! impl_from_num {
    ($($t:ty => $v:ident),* $(,)?) => {
        $(impl From<$t> for Tag {
            fn from(v: $t) -> Tag {
                Tag::$v(v)
            }
        })*
    };
}
impl_from_num! {
    i8 => Byte, i16 => Short, i32 => Int, i64 => Long, f32 => Float, f64 => Double,
}

impl From<String> for Tag {
    fn from(v: String) -> Tag {
        Tag::String(v)
    }
}
impl From<&str> for Tag {
    fn from(v: &str) -> Tag {
        Tag::String(v.to_owned())
    }
}
impl From<List> for Tag {
    fn from(v: List) -> Tag {
        Tag::List(v)
    }
}
impl From<Compound> for Tag {
    fn from(v: Compound) -> Tag {
        Tag::Compound(v)
    }
}
impl From<Vec<i8>> for Tag {
    fn from(v: Vec<i8>) -> Tag {
        Tag::ByteArray(v)
    }
}
impl From<Vec<i32>> for Tag {
    fn from(v: Vec<i32>) -> Tag {
        Tag::IntArray(v)
    }
}
impl From<Vec<i64>> for Tag {
    fn from(v: Vec<i64>) -> Tag {
        Tag::LongArray(v)
    }
}

/// `TAG_List` payload (`net.minecraft.nbt.ListTag` payload part). Element ids may
/// be mixed; the binary codec handles the `{"": v}` wrapper encoding for those.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct List(pub Vec<Tag>);

impl List {
    pub fn new() -> Self {
        List(Vec::new())
    }

    /// Wrap `Vec<Tag>` without validating homogeneity (matching vanilla, which
    /// allows mixed element types).
    pub fn from_vec(v: Vec<Tag>) -> Self {
        List(v)
    }

    pub fn push(&mut self, tag: impl Into<Tag>) {
        self.0.push(tag.into());
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&Tag> {
        self.0.get(index)
    }

    pub fn iter(&self) -> std::slice::Iter<'_, Tag> {
        self.0.iter()
    }

    /// Vanilla `ListTag.getCompound(i)`: element if it is a compound.
    pub fn get_compound(&self, index: usize) -> Option<&Compound> {
        self.0.get(index).and_then(Tag::as_compound)
    }

    /// Vanilla `ListTag.getString(i)` (returns `""` for missing/wrong-type upstream;
    /// here `Option` keeps it lossless).
    pub fn get_str(&self, index: usize) -> Option<&str> {
        self.0.get(index).and_then(Tag::as_str)
    }
}

impl std::ops::Deref for List {
    type Target = Vec<Tag>;
    fn deref(&self) -> &Vec<Tag> {
        &self.0
    }
}
impl std::ops::DerefMut for List {
    fn deref_mut(&mut self) -> &mut Vec<Tag> {
        &mut self.0
    }
}
impl From<Vec<Tag>> for List {
    fn from(v: Vec<Tag>) -> Self {
        List(v)
    }
}
impl IntoIterator for List {
    type Item = Tag;
    type IntoIter = std::vec::IntoIter<Tag>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}
impl<'a> IntoIterator for &'a List {
    type Item = &'a Tag;
    type IntoIter = std::slice::Iter<'a, Tag>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

/// `TAG_Compound` (`net.minecraft.nbt.CompoundTag`), an **insertion-ordered**
/// string→tag map. Vanilla uses `HashMap` (unstable iteration order); we keep
/// insertion order via [`IndexMap`] so the bytes we emit are deterministic —
/// required for diffable chunk/entity NBT.
///
/// The backing [`IndexMap`] is lazily boxed (`Option<Box<...>>`) so empty
/// compounds allocate zero heap bytes and stay 8 bytes inline, shrinking
/// `size_of::<Tag>()` from 72 B → 32 B across the entire workspace.
#[derive(Clone, Debug, Default)]
pub struct Compound {
    map: Option<Box<IndexMap<String, Tag>>>,
}

impl PartialEq for Compound {
    fn eq(&self, other: &Self) -> bool {
        match (&self.map, &other.map) {
            (None, None) => true,
            (Some(a), Some(b)) => a == b,
            (Some(a), None) => a.is_empty(),
            (None, Some(b)) => b.is_empty(),
        }
    }
}

impl Compound {
    #[inline]
    pub const fn new() -> Self {
        Compound { map: None }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.map.as_deref().map_or(0, IndexMap::len)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.map.as_deref().is_none_or(IndexMap::is_empty)
    }

    #[inline]
    pub fn contains_key(&self, key: &str) -> bool {
        self.map.as_deref().is_some_and(|m| m.contains_key(key))
    }

    /// `compound.get(key)`; `None` if absent.
    #[inline]
    pub fn get(&self, key: &str) -> Option<&Tag> {
        self.map.as_deref()?.get(key)
    }

    #[inline]
    pub fn get_mut(&mut self, key: &str) -> Option<&mut Tag> {
        self.map.as_deref_mut()?.get_mut(key)
    }

    /// `compound.put(key, tag)` — replaces in place (keeps insertion order),
    /// returns the previous tag like `Map::put`.
    pub fn insert(&mut self, key: impl Into<String>, tag: Tag) -> Option<Tag> {
        self.map
            .get_or_insert_with(|| Box::new(IndexMap::new()))
            .insert(key.into(), tag)
    }

    /// `compound.remove(key)` — preserves entry order (IndexMap `shift_remove`).
    pub fn remove(&mut self, key: &str) -> Option<Tag> {
        let removed = self.map.as_deref_mut()?.shift_remove(key);
        if self.map.as_deref().is_some_and(IndexMap::is_empty) {
            self.map = None;
        }
        removed
    }

    /// O(1) removal that swaps the removed slot with the last entry — use only
    /// where order doesn't matter.
    pub fn swap_remove(&mut self, key: &str) -> Option<Tag> {
        let removed = self.map.as_deref_mut()?.swap_remove(key);
        if self.map.as_deref().is_some_and(IndexMap::is_empty) {
            self.map = None;
        }
        removed
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.map.as_deref().into_iter().flat_map(|m| m.keys())
    }

    /// Iterate `(key, value)` in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Tag)> {
        self.map
            .as_deref()
            .into_iter()
            .flat_map(|m| m.iter().map(|(k, v)| (k.as_str(), v)))
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&str, &mut Tag)> {
        self.map
            .as_deref_mut()
            .into_iter()
            .flat_map(|m| m.iter_mut().map(|(k, v)| (k.as_str(), v)))
    }

    pub fn into_map(self) -> IndexMap<String, Tag> {
        self.map.map_or_else(IndexMap::new, |m| *m)
    }

    // ---- typed getters (vanilla CompoundTag.getXOrNull style, Option-returning) ----

    pub fn get_byte(&self, key: &str) -> Option<i8> {
        match self.get(key) {
            Some(Tag::Byte(v)) => Some(*v),
            _ => None,
        }
    }
    pub fn get_short(&self, key: &str) -> Option<i16> {
        match self.get(key) {
            Some(Tag::Short(v)) => Some(*v),
            _ => None,
        }
    }
    pub fn get_int(&self, key: &str) -> Option<i32> {
        match self.get(key) {
            Some(Tag::Int(v)) => Some(*v),
            _ => None,
        }
    }
    pub fn get_long(&self, key: &str) -> Option<i64> {
        match self.get(key) {
            Some(Tag::Long(v)) => Some(*v),
            _ => None,
        }
    }
    pub fn get_float(&self, key: &str) -> Option<f32> {
        match self.get(key) {
            Some(Tag::Float(v)) => Some(*v),
            _ => None,
        }
    }
    pub fn get_double(&self, key: &str) -> Option<f64> {
        match self.get(key) {
            Some(Tag::Double(v)) => Some(*v),
            _ => None,
        }
    }
    /// `compound.getString(key)` as `Option<&str>`.
    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Tag::as_str)
    }
    pub fn get_compound(&self, key: &str) -> Option<&Compound> {
        self.get(key).and_then(Tag::as_compound)
    }
    pub fn get_compound_mut(&mut self, key: &str) -> Option<&mut Compound> {
        self.get_mut(key).and_then(Tag::as_compound_mut)
    }
    pub fn get_list(&self, key: &str) -> Option<&List> {
        self.get(key).and_then(Tag::as_list)
    }
    pub fn get_list_mut(&mut self, key: &str) -> Option<&mut List> {
        self.get_mut(key).and_then(Tag::as_list_mut)
    }
    pub fn get_byte_array(&self, key: &str) -> Option<&[i8]> {
        match self.get(key) {
            Some(Tag::ByteArray(v)) => Some(v),
            _ => None,
        }
    }
    pub fn get_int_array(&self, key: &str) -> Option<&[i32]> {
        match self.get(key) {
            Some(Tag::IntArray(v)) => Some(v),
            _ => None,
        }
    }
    pub fn get_long_array(&self, key: &str) -> Option<&[i64]> {
        match self.get(key) {
            Some(Tag::LongArray(v)) => Some(v),
            _ => None,
        }
    }
    /// `compound.getBoolean(key)`: `ByteTag != 0` (vanilla stores bools as bytes).
    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.get_byte(key).map(|b| b != 0)
    }

    // ---- typed putters ----

    pub fn put_byte(&mut self, key: impl Into<String>, v: i8) {
        self.insert(key, Tag::Byte(v));
    }
    pub fn put_short(&mut self, key: impl Into<String>, v: i16) {
        self.insert(key, Tag::Short(v));
    }
    pub fn put_int(&mut self, key: impl Into<String>, v: i32) {
        self.insert(key, Tag::Int(v));
    }
    pub fn put_long(&mut self, key: impl Into<String>, v: i64) {
        self.insert(key, Tag::Long(v));
    }
    pub fn put_float(&mut self, key: impl Into<String>, v: f32) {
        self.insert(key, Tag::Float(v));
    }
    pub fn put_double(&mut self, key: impl Into<String>, v: f64) {
        self.insert(key, Tag::Double(v));
    }
    /// `compound.putBoolean(key, v)` — stored as `Byte(0|1)`.
    pub fn put_bool(&mut self, key: impl Into<String>, v: bool) {
        self.insert(key, Tag::Byte(i8::from(v)));
    }
    pub fn put_str(&mut self, key: impl Into<String>, v: impl Into<String>) {
        self.insert(key, Tag::String(v.into()));
    }
    pub fn put_byte_array(&mut self, key: impl Into<String>, v: Vec<i8>) {
        self.insert(key, Tag::ByteArray(v));
    }
    pub fn put_int_array(&mut self, key: impl Into<String>, v: Vec<i32>) {
        self.insert(key, Tag::IntArray(v));
    }
    pub fn put_long_array(&mut self, key: impl Into<String>, v: Vec<i64>) {
        self.insert(key, Tag::LongArray(v));
    }
    pub fn put_list(&mut self, key: impl Into<String>, v: List) {
        self.insert(key, Tag::List(v));
    }
    pub fn put_compound(&mut self, key: impl Into<String>, v: Compound) {
        self.insert(key, Tag::Compound(v));
    }
}

impl FromIterator<(String, Tag)> for Compound {
    fn from_iter<I: IntoIterator<Item = (String, Tag)>>(iter: I) -> Self {
        let map: IndexMap<String, Tag> = iter.into_iter().collect();
        Compound {
            map: if map.is_empty() { None } else { Some(Box::new(map)) },
        }
    }
}

impl IntoIterator for Compound {
    type Item = (String, Tag);
    type IntoIter = indexmap::map::IntoIter<String, Tag>;
    fn into_iter(self) -> Self::IntoIter {
        self.into_map().into_iter()
    }
}

#[cfg(test)]
mod decode_stack_tests {
    use super::*;

    #[test]
    fn compound_is_boxed_and_tag_is_compact() {
        assert_eq!(std::mem::size_of::<Compound>(), std::mem::size_of::<usize>());
        assert!(
            std::mem::size_of::<Tag>() <= 32,
            "Tag size regressed to {} bytes",
            std::mem::size_of::<Tag>()
        );
        let mut a = Compound::new();
        assert_eq!(a, Compound::default());
        a.put_int("x", 1);
        assert_ne!(a, Compound::new());
        a.remove("x");
        assert!(a.is_empty());
        assert_eq!(a, Compound::new());
    }

    #[test]
    fn decode_stack_runs_on_single_persistent_worker() {
        let caller = std::thread::current().id();
        let (v1, t1) = run_on_decode_stack(|| (21 * 2, std::thread::current().id()));
        let (v2, t2) = run_on_decode_stack(|| (100 + 23, std::thread::current().id()));
        assert_eq!(v1, 42);
        assert_eq!(v2, 123);
        assert_ne!(t1, caller, "must execute on dedicated decode worker thread");
        assert_eq!(t1, t2, "subsequent calls must reuse the same persistent worker");
    }

    #[test]
    fn decode_stack_supports_deep_recursion_on_16mib_stack() {
        // 1,500 frames * ~4 KiB local buffer ≈ 6 MiB of stack frames, well above
        // standard 1–2 MiB test stacks and comfortably inside DECODE_THREAD_STACK.
        #[inline(never)]
        fn burn_stack(depth: usize, acc: u64) -> u64 {
            let mut buf = [0u8; 4096];
            buf[0] = (depth & 0xff) as u8;
            buf[4095] = ((depth >> 4) & 0xff) as u8;
            let buf = std::hint::black_box(&buf);
            if depth == 0 {
                acc.wrapping_add(u64::from(buf[0])).wrapping_add(u64::from(buf[4095]))
            } else {
                let inner = burn_stack(depth - 1, acc.wrapping_add(u64::from(buf[0])));
                std::hint::black_box(inner.wrapping_add(u64::from(buf[4095])))
            }
        }

        let total = run_on_decode_stack(|| burn_stack(1_500, 0));
        assert!(total > 0);
    }

    #[test]
    fn decode_stack_nested_reentrant_calls_run_inline() {
        let outer = run_on_decode_stack(|| {
            let t_outer = std::thread::current().id();
            let local = [10u8, 20, 30, 40];
            let (sum, t_inner) = run_on_decode_stack_scoped(|| {
                let t_mid = std::thread::current().id();
                let nested = run_on_decode_stack(move || {
                    assert_eq!(std::thread::current().id(), t_mid);
                    5u32
                });
                let s: u32 = local.iter().map(|&b| u32::from(b)).sum();
                (s + nested, t_mid)
            });
            assert_eq!(t_outer, t_inner);
            sum
        });
        assert_eq!(outer, 105);
    }

    #[test]
    fn decode_stack_panic_unwinds_and_worker_survives() {
        let before_tid = run_on_decode_stack(|| std::thread::current().id());

        let err = catch_unwind(|| {
            run_on_decode_stack(|| -> usize {
                panic!("intentional decode worker panic");
            })
        })
        .expect_err("panic must propagate to caller");
        let msg = err
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| err.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("");
        assert!(msg.contains("intentional decode worker panic"), "unexpected panic: {msg:?}");

        // Nested panic inside a re-entrant call must also unwind cleanly.
        let nested_err = catch_unwind(|| {
            run_on_decode_stack(|| {
                run_on_decode_stack_scoped(|| -> () {
                    panic!("nested decode panic");
                })
            })
        });
        assert!(nested_err.is_err());

        // Worker must still be alive and the very same thread.
        let (after_val, after_tid) = run_on_decode_stack(|| (777, std::thread::current().id()));
        assert_eq!(after_val, 777);
        assert_eq!(before_tid, after_tid, "worker must survive unwinding panics");
    }

    #[test]
    fn decode_stack_scoped_borrows_slice_without_cloning() {
        let mut owned = Vec::new();
        let mut c = Compound::new();
        c.put_str("hello", "world");
        c.put_int("n", 99);
        write_network(&Tag::Compound(c.clone()), &mut owned).unwrap();

        let slice: &[u8] = &owned;
        let slice_ptr = slice.as_ptr() as usize;
        let mut observed_ptr = 0usize;

        let (decoded, tail) = run_on_decode_stack_scoped(|| {
            observed_ptr = slice.as_ptr() as usize;
            let mut cur = slice;
            let tag = read_network(&mut cur).unwrap();
            (tag, cur)
        });

        assert_eq!(observed_ptr, slice_ptr, "scoped call must borrow original slice in place");
        assert_eq!(decoded, Tag::Compound(c));
        assert!(tail.is_empty());
    }

    #[test]
    fn decode_stack_concurrent_callers_serialize_cleanly() {
        let handles: Vec<_> = (0..4usize)
            .map(|tid| {
                std::thread::spawn(move || {
                    for iter in 0..40usize {
                        let buf = [tid as u8, iter as u8, 3, 4];
                        if tid == 2 && iter == 17 {
                            let res = catch_unwind(|| {
                                run_on_decode_stack_scoped(|| -> usize {
                                    panic!("concurrent test panic");
                                })
                            });
                            assert!(res.is_err());
                            continue;
                        }
                        let sum = run_on_decode_stack_scoped(|| {
                            buf.iter().map(|&b| usize::from(b)).sum::<usize>()
                        });
                        assert_eq!(sum, tid + iter + 7);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
    }
}
