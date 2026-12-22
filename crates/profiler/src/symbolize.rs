//! Symbolization of sampled PCs — always off the sampled threads.
//!
//! Resolution order for a PC:
//!
//! 1. Registered plugin code ranges ([`crate::register_code_range`], published by the
//!    plugin host from each component's `Component::image_range`): the source
//!    is the registered `plugin:<name>`; the frame name is the perf-map name
//!    when the PC also falls in `/tmp/perf-<pid>.map`, else `<name>+0x<offset>`.
//! 2. `/tmp/perf-<pid>.map` — a JIT PC with no registered range: the
//!    perf-map name is the frame name and the source is `plugin:<name>` (the
//!    old engine-global guess; a plugin is identified only when its host
//!    registered the range).
//! 3. `/proc/self/maps` — the executable mapping containing the PC; a detached
//!    `.debug` sidecar (located via ELF `.gnu_debuglink` or a sibling
//!    `<module>.debug` file, since `addr2line 0.26.1` ignores `.gnu_debuglink`)
//!    is tried first via `addr2line::Loader` for full DWARF frames (inlined
//!    callers included), falling back cleanly to `<module>` itself (embedded
//!    DWARF or ELF `.symtab`), else `module+0xoffset`. Rust symbols go through
//!    `rustc-demangle` (the loader's own `FunctionName::demangle` already
//!    applies it for DWARF names).
//!
//! The probe handed to the loader is the module's link-time virtual address
//! (SVMA). `base` is the link-time address of the mapping's first byte:
//! `map_offset - (p_offset & !(p_align-1)) + (p_vaddr & !(p_align-1))`, taken
//! from the `PT_LOAD` whose page-rounded file range holds the mapping's file
//! offset, and `svma = pc - map.start + base`. For a PIE or shared object
//! the first `PT_LOAD` has aligned `p_vaddr == p_offset`, so `base` is just
//! the mapping's file offset; for `ET_EXEC` it is the preferred base. The
//! handler stores each return address one byte earlier, so every PC names an
//! executed instruction (the innermost the current one, the rest the call
//! sites).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};

/// Standard IEEE 802.3 CRC-32 lookup table (reversed polynomial `0xedb8_8320`),
/// matching GDB/binutils `gnu_debuglink_crc32` (`bfd_calc_gnu_debuglink_crc32`).
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// Compute the GNU `.gnu_debuglink` CRC-32 checksum over `bytes`.
pub fn gnu_debuglink_crc32(bytes: &[u8]) -> u32 {
    !update_crc32(!0u32, bytes)
}

fn update_crc32(mut crc: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        let idx = ((crc ^ u32::from(b)) & 0xff) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    crc
}

/// Stream-compute the GNU `.gnu_debuglink` CRC-32 of a file on disk.
fn gnu_debuglink_crc32_file(path: &Path) -> Option<u32> {
    let mut file = File::open(path).ok()?;
    let mut crc = !0u32;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        crc = update_crc32(crc, &buf[..n]);
    }
    Some(!crc)
}

/// Reject empty names, separators, drive prefixes, and `.`/`..` so a crafted
/// `.gnu_debuglink` section can never traverse outside the module's directory.
fn is_safe_debuglink_name(name: &str) -> bool {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains('\0') {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!((comps.next(), comps.next()), (Some(Component::Normal(_)), None))
}

/// Parse the payload of an ELF `.gnu_debuglink` section:
/// NUL-terminated basename, NUL-padded to a 4-byte boundary, followed by the
/// 4-byte CRC-32 of the sidecar `.debug` file in the ELF's endianness.
pub fn parse_gnu_debuglink(data: &[u8], little_endian: bool) -> Option<(String, u32)> {
    let nul = data.iter().position(|&b| b == 0)?;
    if nul == 0 {
        return None;
    }
    let name = std::str::from_utf8(&data[..nul]).ok()?;
    if !is_safe_debuglink_name(name) {
        return None;
    }
    // 4-byte alignment after the NUL terminator: align(nul + 1, 4).
    let crc_offset = nul.checked_add(4)? & !3;
    let crc_bytes: [u8; 4] = data.get(crc_offset..crc_offset.checked_add(4)?)?.try_into().ok()?;
    let crc = if little_endian {
        u32::from_le_bytes(crc_bytes)
    } else {
        u32::from_be_bytes(crc_bytes)
    };
    Some((name.to_owned(), crc))
}

enum DebuglinkState {
    /// File is not an ELF or contains no `.gnu_debuglink` section.
    Absent,
    /// ELF contains a `.gnu_debuglink` section, but its payload is malformed
    /// or attempts path traversal.
    Invalid,
    /// Valid `.gnu_debuglink` `(basename, expected_crc32)`.
    Present(String, u32),
}

/// Header-only read of the `.gnu_debuglink` section from an ELF32/ELF64 file.
/// Avoids mapping the entire executable just to inspect a ~24-byte section.
pub fn read_gnu_debuglink(path: &Path) -> Option<(String, u32)> {
    match read_gnu_debuglink_state(path) {
        DebuglinkState::Present(name, crc) => Some((name, crc)),
        DebuglinkState::Absent | DebuglinkState::Invalid => None,
    }
}

fn read_gnu_debuglink_state(path: &Path) -> DebuglinkState {
    const SHN_XINDEX: u16 = 0xffff;
    const SHT_NOBITS: u32 = 8;
    const MAX_SHDR_BYTES: u64 = 64 * 1024 * 1024;
    const MAX_SHSTRTAB_BYTES: u64 = 16 * 1024 * 1024;
    const MAX_DEBUGLINK_BYTES: u64 = 4096;

    let Ok(mut f) = File::open(path) else {
        return DebuglinkState::Absent;
    };
    let mut ident = [0u8; 16];
    if f.read_exact(&mut ident).is_err() || &ident[0..4] != b"\x7fELF" {
        return DebuglinkState::Absent;
    }
    let is_64 = match ident[4] {
        1 => false,
        2 => true,
        _ => return DebuglinkState::Absent,
    };
    let le = match ident[5] {
        1 => true,
        2 => false,
        _ => return DebuglinkState::Absent,
    };

    let read_u16 = |b: &[u8], off: usize| -> Option<u16> {
        let arr: [u8; 2] = b.get(off..off + 2)?.try_into().ok()?;
        Some(if le { u16::from_le_bytes(arr) } else { u16::from_be_bytes(arr) })
    };
    let read_u32 = |b: &[u8], off: usize| -> Option<u32> {
        let arr: [u8; 4] = b.get(off..off + 4)?.try_into().ok()?;
        Some(if le { u32::from_le_bytes(arr) } else { u32::from_be_bytes(arr) })
    };
    let read_u64 = |b: &[u8], off: usize| -> Option<u64> {
        let arr: [u8; 8] = b.get(off..off + 8)?.try_into().ok()?;
        Some(if le { u64::from_le_bytes(arr) } else { u64::from_be_bytes(arr) })
    };

    let (shoff, shentsize, shnum_raw, shstrndx_raw) = if is_64 {
        let mut head = [0u8; 64];
        head[..16].copy_from_slice(&ident);
        if f.read_exact(&mut head[16..]).is_err() {
            return DebuglinkState::Absent;
        }
        let (Some(shoff), Some(shentsize), Some(shnum), Some(shstrndx)) = (
            read_u64(&head, 40),
            read_u16(&head, 58),
            read_u16(&head, 60),
            read_u16(&head, 62),
        ) else {
            return DebuglinkState::Absent;
        };
        if shentsize < 64 {
            return DebuglinkState::Absent;
        }
        (shoff, u64::from(shentsize), shnum, shstrndx)
    } else {
        let mut head = [0u8; 52];
        head[..16].copy_from_slice(&ident);
        if f.read_exact(&mut head[16..]).is_err() {
            return DebuglinkState::Absent;
        }
        let (Some(shoff), Some(shentsize), Some(shnum), Some(shstrndx)) = (
            read_u32(&head, 32),
            read_u16(&head, 46),
            read_u16(&head, 48),
            read_u16(&head, 50),
        ) else {
            return DebuglinkState::Absent;
        };
        if shentsize < 40 {
            return DebuglinkState::Absent;
        }
        (u64::from(shoff), u64::from(shentsize), shnum, shstrndx)
    };

    if shoff == 0 {
        return DebuglinkState::Absent;
    }

    // Parse a section header entry: (sh_name, sh_type, sh_offset, sh_size, sh_link).
    let parse_shdr = |buf: &[u8]| -> Option<(u32, u32, u64, u64, u32)> {
        if is_64 {
            Some((
                read_u32(buf, 0)?,
                read_u32(buf, 4)?,
                read_u64(buf, 24)?,
                read_u64(buf, 32)?,
                read_u32(buf, 40)?,
            ))
        } else {
            Some((
                read_u32(buf, 0)?,
                read_u32(buf, 4)?,
                u64::from(read_u32(buf, 16)?),
                u64::from(read_u32(buf, 20)?),
                read_u32(buf, 24)?,
            ))
        }
    };

    // Resolve ELF extended section numbering when `e_shnum == 0` or `e_shstrndx == SHN_XINDEX`.
    let (shnum, shstrndx) = if shnum_raw == 0 || shstrndx_raw == SHN_XINDEX {
        let mut sh0 = vec![0u8; shentsize as usize];
        if f.seek(SeekFrom::Start(shoff)).is_err() || f.read_exact(&mut sh0).is_err() {
            return DebuglinkState::Absent;
        }
        let Some((_, _, _, sh0_size, sh0_link)) = parse_shdr(&sh0) else {
            return DebuglinkState::Absent;
        };
        let shnum = if shnum_raw == 0 { sh0_size } else { u64::from(shnum_raw) };
        let shstrndx = if shstrndx_raw == SHN_XINDEX {
            u64::from(sh0_link)
        } else {
            u64::from(shstrndx_raw)
        };
        (shnum, shstrndx)
    } else {
        (u64::from(shnum_raw), u64::from(shstrndx_raw))
    };

    let Some(table_bytes) = shnum.checked_mul(shentsize) else {
        return DebuglinkState::Absent;
    };
    if shnum == 0 || shstrndx == 0 || shstrndx >= shnum || table_bytes > MAX_SHDR_BYTES {
        return DebuglinkState::Absent;
    }

    let mut shdrs = vec![0u8; table_bytes as usize];
    if f.seek(SeekFrom::Start(shoff)).is_err() || f.read_exact(&mut shdrs).is_err() {
        return DebuglinkState::Absent;
    }

    let shstr_slice = &shdrs[(shstrndx * shentsize) as usize..((shstrndx + 1) * shentsize) as usize];
    let Some((_, shstr_type, shstr_off, shstr_size, _)) = parse_shdr(shstr_slice) else {
        return DebuglinkState::Absent;
    };
    if shstr_type == SHT_NOBITS || shstr_size == 0 || shstr_size > MAX_SHSTRTAB_BYTES {
        return DebuglinkState::Absent;
    }
    let mut shstrtab = vec![0u8; shstr_size as usize];
    if f.seek(SeekFrom::Start(shstr_off)).is_err() || f.read_exact(&mut shstrtab).is_err() {
        return DebuglinkState::Absent;
    }

    for i in 0..shnum {
        let entry = &shdrs[(i * shentsize) as usize..((i + 1) * shentsize) as usize];
        let Some((sh_name, sh_type, sh_offset, sh_size, _)) = parse_shdr(entry) else {
            continue;
        };
        let name_off = sh_name as usize;
        if name_off >= shstrtab.len() {
            continue;
        }
        let rest = &shstrtab[name_off..];
        let name_end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
        if &rest[..name_end] != b".gnu_debuglink" {
            continue;
        }
        if sh_type == SHT_NOBITS || sh_size == 0 || sh_size > MAX_DEBUGLINK_BYTES {
            return DebuglinkState::Invalid;
        }
        let mut payload = vec![0u8; sh_size as usize];
        if f.seek(SeekFrom::Start(sh_offset)).is_err() || f.read_exact(&mut payload).is_err() {
            return DebuglinkState::Invalid;
        }
        return match parse_gnu_debuglink(&payload, le) {
            Some((name, crc)) => DebuglinkState::Present(name, crc),
            None => DebuglinkState::Invalid,
        };
    }

    DebuglinkState::Absent
}

/// Append `.debug` to `module_path` without replacing an existing extension
/// (e.g. `/usr/lib/libfoo.so.1` → `/usr/lib/libfoo.so.1.debug`).
fn sibling_debug_path(module_path: &Path) -> PathBuf {
    let mut os = module_path.as_os_str().to_os_string();
    os.push(".debug");
    PathBuf::from(os)
}

/// Locate a detached `.debug` sidecar file for `module_path`, if present.
///
/// Resolution order:
/// 1. If `module_path` is an ELF containing a `.gnu_debuglink` section with
///    `(name, expected_crc)`, search `<dir>/<name>` then `<dir>/.debug/<name>`
///    and accept the first existing file whose IEEE CRC-32 matches
///    `expected_crc`. If `.gnu_debuglink` is present (or malformed) and no
///    CRC-verified sidecar is found, returns `None` so callers fall back
///    cleanly to `module_path` instead of loading stale or mismatched DWARF.
/// 2. Otherwise (no `.gnu_debuglink` section), check for a conventional
///    sibling `<module_path>.debug` file.
pub fn resolve_debug_sidecar(module_path: &Path) -> Option<PathBuf> {
    match read_gnu_debuglink_state(module_path) {
        DebuglinkState::Present(link_name, expected_crc) => {
            let dir = module_path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            for candidate in [dir.join(&link_name), dir.join(".debug").join(&link_name)] {
                if candidate.is_file()
                    && gnu_debuglink_crc32_file(&candidate).is_some_and(|crc| crc == expected_crc)
                {
                    return Some(candidate);
                }
            }
            None
        }
        DebuglinkState::Invalid => None,
        DebuglinkState::Absent => {
            let sibling = sibling_debug_path(module_path);
            sibling.is_file().then_some(sibling)
        }
    }
}

#[cfg(all(
    feature = "signal-sampler",
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod linux_impl {
    use std::collections::HashMap;
    use std::fs::File;
    use std::io::{Read, Seek};
    use std::path::Path;

    use crate::code_range::source_for;
    use crate::report::{Frame, Symbols};

    use super::resolve_debug_sidecar;

    /// One `x` mapping from `/proc/self/maps`.
    #[derive(Clone, Debug)]
    struct MapEntry {
        lo: u64,
        hi: u64,
        /// Link-time address of the mapping's first byte:
        /// `map_offset - p_offset_aligned + p_vaddr_aligned`. The PC's SVMA is
        /// `pc - lo + base`.
        base: u64,
        module: usize,
    }

    /// A mapped file (one entry per distinct path).
    struct Module {
        /// Full pathname from maps.
        path: String,
        /// File name for `native:` sources and `module+0xoffset`.
        basename: String,
        /// Lazy detached `.debug` sidecar loader (via `.gnu_debuglink` or
        /// `<path>.debug`) — `None` is stored as no sidecar and not retried.
        debug_loader: Option<addr2line::Loader>,
        debug_loader_tried: bool,
        /// Lazy primary module loader (`<path>` — embedded DWARF or `.symtab`
        /// fallback). `None` is stored as no loader and not retried.
        loader: Option<addr2line::Loader>,
        loader_tried: bool,
    }

    /// One `/tmp/perf-<pid>.map` entry.
    #[derive(Clone, Debug)]
    struct PerfEntry {
        lo: u64,
        hi: u64,
        name: String,
    }

    /// PC → symbolized frames resolver. Cheap to construct; real work is lazy
    /// per PC with a memo cache.
    pub struct Symbolizer {
        maps: Vec<MapEntry>,
        modules: Vec<Module>,
        perf: Vec<PerfEntry>,
        cache: HashMap<u64, Vec<Frame>>,
        dwarf_hits: u64,
        named_hits: u64,
        misses: u64,
    }

    impl Symbolizer {
        /// Read `/proc/self/maps` and `/tmp/perf-<pid>.map`.
        pub fn new() -> Symbolizer {
            let mut s = Symbolizer {
                maps: Vec::new(),
                modules: Vec::new(),
                perf: Vec::new(),
                cache: HashMap::new(),
                dwarf_hits: 0,
                named_hits: 0,
                misses: 0,
            };
            s.refresh();
            s
        }

        /// Re-read `/proc/self/maps` and `/tmp/perf-<pid>.map`, keeping the
        /// memo cache and any lazily-opened DWARF loaders. Call once before
        /// symbolizing a batch so modules mapped and JIT ranges emitted during
        /// the session resolve too.
        pub fn refresh(&mut self) {
            let mut path_index: HashMap<String, usize> = self
                .modules
                .iter()
                .enumerate()
                .map(|(i, m)| (m.path.clone(), i))
                .collect();
            let mut maps: Vec<MapEntry> = Vec::new();
            if let Ok(text) = std::fs::read_to_string("/proc/self/maps") {
                for line in text.lines() {
                    if let Some(entry) = parse_map_line(line, &mut self.modules, &mut path_index) {
                        maps.push(entry);
                    }
                }
            }
            maps.sort_by_key(|e| e.lo);
            self.maps = maps;
            self.perf = read_perf_map();
        }

        /// How frames resolved so far — feeds `meta.symbols`.
        pub fn quality(&self) -> Symbols {
            if self.dwarf_hits > 0 {
                Symbols::Dwarf
            } else if self.named_hits > 0 {
                Symbols::Symtab
            } else {
                Symbols::None
            }
        }

        /// Symbolize one PC. Innermost frame first; a DWARF inline chain expands
        /// to several frames with the inlined callee first.
        pub fn frames(&mut self, pc: u64) -> Vec<Frame> {
            if let Some(hit) = self.cache.get(&pc) {
                return hit.clone();
            }
            let frames = self.resolve(pc);
            if frames.len() <= 32 {
                self.cache.insert(pc, frames.clone());
            }
            frames
        }

        /// The perf-map name for `pc`, if `/tmp/perf-<pid>.map` holds it.
        fn perf_name(&self, pc: u64) -> Option<String> {
            self.perf
                .iter()
                .find(|e| e.lo <= pc && pc < e.hi)
                .map(|e| e.name.clone())
        }

        fn resolve(&mut self, pc: u64) -> Vec<Frame> {
            // -- 1. plugin code ranges (the host knows which plugin owns which
            //       compiled image; the perf map alone cannot say). --------------
            if let Some((source, offset)) = source_for(pc) {
                let name = match self.perf_name(pc) {
                    Some(name) => {
                        self.named_hits += 1;
                        name
                    }
                    None => {
                        self.misses += 1;
                        let short = source.strip_prefix("plugin:").unwrap_or(&source);
                        format!("{short}+0x{offset:x}")
                    }
                };
                return vec![Frame { source, name }];
            }

            // -- 2. perf map (JIT, no registered range) ---------------------------
            if let Some(entry) = self.perf.iter().find(|e| e.lo <= pc && pc < e.hi) {
                self.named_hits += 1;
                let name = entry.name.clone();
                return vec![Frame {
                    source: format!("plugin:{name}"),
                    name,
                }];
            }

            // -- 3. mapped file ----------------------------------------------------
            let idx = match self.maps.binary_search_by(|e| {
                if pc < e.lo {
                    std::cmp::Ordering::Greater
                } else if pc >= e.hi {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Equal
                }
            }) {
                Ok(i) => i,
                Err(_) => {
                    self.misses += 1;
                    return vec![Frame {
                        name: format!("0x{pc:x}"),
                        source: "native:<anon>".into(),
                    }];
                }
            };
            let entry = &self.maps[idx];
            if entry.module == usize::MAX {
                self.misses += 1;
                return vec![Frame {
                    name: format!("anon+0x{:x}", pc - entry.lo),
                    source: "native:<anon>".into(),
                }];
            }
            let mi = entry.module;
            // Sampled PCs are executed addresses (the handler stores return
            // addresses already adjusted by one byte). `base` is the link-time
            // address of the mapping's first byte, so `svma` is the module's
            // link-time address — what `addr2line::Loader` wants for ELF
            // (`relative_address_base() == 0`).
            let svma = pc.saturating_sub(entry.lo).saturating_add(entry.base);
            let frames = self.resolve_module(mi, svma);
            if frames.is_empty() {
                self.misses += 1;
                let module = &self.modules[mi];
                return vec![Frame {
                    name: format!("{}+0x{svma:x}", module.basename),
                    source: format!("native:{}", module.basename),
                }];
            }
            let module = &self.modules[mi];
            // Inlined frames often carry only a bare DWARF name (`next`,
            // `call_mut`): they take the source of the frame they were inlined
            // into (frames are innermost first, so walk from the outermost).
            let mut out: Vec<Frame> = Vec::with_capacity(frames.len());
            let mut outer = format!("native:{}", module.basename);
            for name in frames.iter().rev() {
                if let Some(krate) = crate_of(name) {
                    outer = krate.to_string();
                }
                out.push(Frame {
                    source: outer.clone(),
                    name: name.clone(),
                });
            }
            out.reverse();
            out
        }

        /// Resolve one link-time address inside `module`, innermost frame first.
        ///
        /// `addr2line 0.26.1` ignores ELF `.gnu_debuglink`, so we probe a
        /// detached `.debug` sidecar first (via [`resolve_debug_sidecar`]) and
        /// fall back cleanly to `<module.path>` (embedded DWARF / `.symtab`).
        fn resolve_module(&mut self, mi: usize, svma: u64) -> Vec<String> {
            // 1. Detached `.debug` sidecar (full DWARF inline chains + symtab).
            {
                let module = &mut self.modules[mi];
                if !module.debug_loader_tried {
                    module.debug_loader_tried = true;
                    if let Some(debug_path) = resolve_debug_sidecar(Path::new(&module.path)) {
                        module.debug_loader = addr2line::Loader::new(&debug_path).ok();
                    }
                }
            }
            if let Some(loader) = self.modules[mi].debug_loader.as_ref() {
                let (frames, dwarf_hits, named_hits) = query_loader(loader, svma);
                self.dwarf_hits += dwarf_hits;
                self.named_hits += named_hits;
                if !frames.is_empty() {
                    return frames;
                }
            }

            // 2. Fallback to the mapped binary itself (embedded DWARF or `.symtab`).
            {
                let module = &mut self.modules[mi];
                if !module.loader_tried {
                    module.loader_tried = true;
                    module.loader = addr2line::Loader::new(Path::new(&module.path)).ok();
                }
            }
            let Some(loader) = self.modules[mi].loader.as_ref() else {
                return Vec::new();
            };
            let (frames, dwarf_hits, named_hits) = query_loader(loader, svma);
            self.dwarf_hits += dwarf_hits;
            self.named_hits += named_hits;
            frames
        }
    }

    fn query_loader(loader: &addr2line::Loader, svma: u64) -> (Vec<String>, u64, u64) {
        let mut out = Vec::new();
        let mut dwarf_hits = 0;
        let mut named_hits = 0;
        if let Ok(mut iter) = loader.find_frames(svma) {
            // FrameIter is a fallible_iterator (next() yields
            // Result<Option<Frame>>); a mid-walk error stops the chain but
            // keeps the frames read so far.
            while let Ok(Some(fr)) = iter.next() {
                if let Some(function) = &fr.function {
                    dwarf_hits += 1;
                    if let Ok(name) = function.demangle() {
                        out.push(name.into_owned());
                    } else if let Ok(name) = function.raw_name() {
                        out.push(demangle(&name));
                    }
                }
            }
        }
        if out.is_empty() {
            if let Some(raw) = loader.find_symbol(svma) {
                named_hits += 1;
                out.push(demangle(raw));
            }
        }
        (out, dwarf_hits, named_hits)
    }

    /// The crate a demangled Rust path starts with: `beichen_server::tick::run`
    /// → `beichen_server`, `<alloc::vec::Vec<T> as Extend>::extend` → `alloc`.
    /// None for a bare name (`next`) or anything else that is not
    /// `identifier::…` (C symbols, `<fn() -> …>` shims).
    fn crate_of(name: &str) -> Option<&str> {
        let path = name.trim_start_matches(['<', '&']);
        let path = path.strip_prefix("mut ").unwrap_or(path);
        let end = path.find("::")?;
        let krate = &path[..end];
        (!krate.is_empty() && krate.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
            .then_some(krate)
    }

    fn demangle(raw: &str) -> String {
        match rustc_demangle::try_demangle(raw) {
            Ok(d) => format!("{d:#}"),
            Err(_) => raw.to_string(),
        }
    }

    fn parse_map_line(
        line: &str,
        modules: &mut Vec<Module>,
        path_index: &mut HashMap<String, usize>,
    ) -> Option<MapEntry> {
        let mut it = line.split_whitespace();
        let range = it.next()?;
        let perms = it.next()?;
        if !perms.contains('x') {
            return None;
        }
        let offset = u64::from_str_radix(it.next()?, 16).ok()?;
        // dev + inode are skipped; the path may contain spaces.
        it.next()?;
        it.next()?;
        let path = it.collect::<Vec<_>>().join(" ");

        let (lo, hi) = range.split_once('-')?;
        let lo = u64::from_str_radix(lo, 16).ok()?;
        let hi = u64::from_str_radix(hi, 16).ok()?;

        let module = if path.is_empty() || path.starts_with('[') || path.ends_with("(deleted)") {
            usize::MAX
        } else {
            match path_index.get(&path) {
                Some(&i) => i,
                None => {
                    let basename = Path::new(&path)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.clone());
                    modules.push(Module {
                        basename,
                        path: path.clone(),
                        debug_loader: None,
                        debug_loader_tried: false,
                        loader: None,
                        loader_tried: false,
                    });
                    let i = modules.len() - 1;
                    path_index.insert(path.clone(), i);
                    i
                }
            }
        };
        // `svma = pc - lo + base`: the mapping's own file offset is the file
        // offset of its first page, so the segment's link-time displacement is
        // added to it. The base travels with the mapping, not the module.
        let base = if module == usize::MAX {
            0
        } else {
            elf_load_base(&path, offset).unwrap_or(lo.saturating_sub(offset))
        };
        Some(MapEntry {
            lo,
            hi,
            base,
            module,
        })
    }

    /// Read `<start-hex> <len-hex> <name>` lines of `/tmp/perf-<pid>.map`.
    fn read_perf_map() -> Vec<PerfEntry> {
        // SAFETY: getpid has no preconditions.
        let pid = unsafe { libc::getpid() };
        let path = format!("/tmp/perf-{pid}.map");
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for line in text.lines() {
            let mut it = line.split_whitespace();
            let (Some(lo), Some(len)) = (it.next(), it.next()) else {
                continue;
            };
            let name = it.collect::<Vec<_>>().join(" ");
            if name.is_empty() {
                continue;
            }
            let (Ok(lo), Ok(len)) = (u64::from_str_radix(lo, 16), u64::from_str_radix(len, 16))
            else {
                continue;
            };
            out.push(PerfEntry {
                lo,
                hi: lo.saturating_add(len),
                name,
            });
        }
        out.sort_by_key(|e| e.lo);
        out
    }

    /// Link-time address of the first byte of the mapping at file offset
    /// `map_offset`: `map_offset - (p_offset & !(p_align-1)) +
    /// (p_vaddr & !(p_align-1))`, i.e. the mapping's file offset plus the owning
    /// `PT_LOAD`'s link-time displacement. The caller adds the PC's offset
    /// inside the mapping: `svma = pc - lo + base`.
    ///
    /// `/proc/self/maps` reports a mapping start that is *not* the segment's
    /// `p_offset`: the kernel rounds the mapping down to a page, so the `x`
    /// mapping of a segment can sit below `p_offset` (a segment with
    /// `p_offset = 0xd2210, p_vaddr = 0xd3210, p_align = 0x1000` maps at file
    /// offset `0xd2000`). The segment is therefore matched by its page-rounded
    /// bounds, `p_offset & !(p_align-1) <= map_offset < p_offset + p_filesz`, and
    /// when several fit the executable one wins; with no fit at all an `x`
    /// mapping falls back to the executable `PT_LOAD`.
    ///
    /// The displacement is taken between the page-aligned `p_vaddr` and
    /// `p_offset`, so the in-page displacement of the mapping start cancels: the
    /// mapping's `map_offset` is itself page-aligned. For a PIE or shared object
    /// the first `PT_LOAD` has aligned `p_vaddr == p_offset`, so the base is the
    /// mapping's own file offset; for `ET_EXEC` it is the preferred base.
    /// Header-only read; `None` on any parse trouble (the caller falls back to
    /// `map_start - map_offset`).
    fn elf_load_base(path: &str, map_offset: u64) -> Option<u64> {
        let mut f = File::open(path).ok()?;
        let mut head = [0u8; 64];
        f.read_exact(&mut head).ok()?;
        if &head[0..4] != b"\x7fELF" || head[4] != 2 || head[5] != 1 {
            return None; // not ELF64 little-endian
        }
        let u16at = |off: usize| u16::from_le_bytes([head[off], head[off + 1]]);
        let u32at = |b: &[u8], off: usize| -> Option<u32> {
            Some(u32::from_le_bytes(b[off..off + 4].try_into().ok()?))
        };
        let u64at = |b: &[u8], off: usize| -> Option<u64> {
            Some(u64::from_le_bytes(b[off..off + 8].try_into().ok()?))
        };
        let phoff = u64at(&head, 32)?;
        let phentsize = u16at(54) as u64;
        let phnum = u16at(56) as u64;
        if phnum == 0 || phnum >= 0x100 || phentsize < 56 {
            return None;
        }
        let mut phdrs = vec![0u8; (phentsize * phnum) as usize];
        f.seek(std::io::SeekFrom::Start(phoff)).ok()?;
        f.read_exact(&mut phdrs).ok()?;
        let load = |i: usize| -> Option<(u32, u32, u64, u64, u64, u64)> {
            let ph = &phdrs[i * phentsize as usize..];
            Some((
                u32at(ph, 0)?,
                u32at(ph, 4)?,
                u64at(ph, 8)?,
                u64at(ph, 16)?,
                u64at(ph, 32)?,
                u64at(ph, 48)?,
            ))
        };
        // The mapping's file offset is page-aligned, so containment is tested
        // against the segment's page-rounded start, never the raw `p_offset`.
        let holds = |p_offset: u64, p_filesz: u64, p_align: u64| -> bool {
            let base = if p_align > 1 {
                p_offset & !(p_align - 1)
            } else {
                p_offset
            };
            map_offset >= base && map_offset < p_offset.saturating_add(p_filesz)
        };
        let mut first: Option<u64> = None;
        let mut exec: Option<u64> = None;
        let mut hit: Option<u64> = None;
        let mut hit_exec: Option<u64> = None;
        for i in 0..phnum as usize {
            let (p_type, p_flags, p_offset, p_vaddr, p_filesz, p_align) = load(i)?;
            if p_type != 1 || p_filesz == 0 {
                continue; // PT_LOAD carrying file content only
            }
            let aligned = |v: u64| if p_align > 1 { v & !(p_align - 1) } else { v };
            // base = map_offset - p_offset_aligned + p_vaddr_aligned; the
            // mapping's `map_offset` is page-aligned, so the in-page displacement
            // cancels and only the aligned difference is needed.
            let base = aligned(p_vaddr)
                .saturating_sub(aligned(p_offset))
                .saturating_add(map_offset);
            if first.is_none() {
                first = Some(base);
            }
            let is_exec = p_flags & 1 != 0;
            if is_exec && exec.is_none() {
                exec = Some(base);
            }
            if holds(p_offset, p_filesz, p_align) {
                if hit.is_none() {
                    hit = Some(base);
                }
                if is_exec {
                    hit_exec = Some(base);
                }
            }
        }
        // Exact segment, executable preferred; else the executable segment (an
        // `x` mapping always belongs to one); else the first `PT_LOAD`.
        hit_exec.or(hit).or(exec).or(first)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn registered_ranges_identify_plugins_independently_of_perf_names() {
            let image = Box::new([0u8; 128]);
            let start = image.as_ptr() as usize;
            crate::register_code_range(start, start + 64, "plugin:first");
            crate::register_code_range(start + 64, start + 128, "plugin:second");
            let mut symbols = Symbolizer {
                maps: Vec::new(),
                modules: Vec::new(),
                perf: vec![
                    PerfEntry {
                        lo: start as u64 + 16,
                        hi: start as u64 + 32,
                        name: "shared-function-name".into(),
                    },
                    PerfEntry {
                        lo: start as u64 + 80,
                        hi: start as u64 + 96,
                        name: "shared-function-name".into(),
                    },
                ],
                cache: HashMap::new(),
                dwarf_hits: 0,
                named_hits: 0,
                misses: 0,
            };
            for (offset, source) in [(17, "plugin:first"), (81, "plugin:second")] {
                let frames = symbols.frames(start as u64 + offset);
                assert_eq!(frames.len(), 1);
                assert_eq!(frames[0].source, source);
                assert_eq!(frames[0].name, "shared-function-name");
            }
            for (offset, source, name) in [
                (0, "plugin:first", "first+0x0"),
                (7, "plugin:first", "first+0x7"),
                (64, "plugin:second", "second+0x0"),
                (127, "plugin:second", "second+0x3f"),
            ] {
                let frames = symbols.frames(start as u64 + offset);
                assert_eq!(frames[0].source, source);
                assert_eq!(frames[0].name, name);
            }
            let frames = symbols.frames(start as u64 + 128);
            assert_eq!(frames[0].source, "native:<anon>");
        }
    }
}

#[cfg(all(
    feature = "signal-sampler",
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use linux_impl::Symbolizer;

#[cfg(test)]
mod debuglink_tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "beichen-profiler-debuglink-{label}-{}-{seq}",
                std::process::id(),
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    /// Encode a `.gnu_debuglink` section payload (`name\0` + 0..3 pad bytes + 4-byte CRC).
    fn encode_debuglink_payload(name: &str, crc: u32, little_endian: bool) -> Vec<u8> {
        let mut out = name.as_bytes().to_vec();
        out.push(0);
        while out.len() % 4 != 0 {
            out.push(0);
        }
        if little_endian {
            out.extend_from_slice(&crc.to_le_bytes());
        } else {
            out.extend_from_slice(&crc.to_be_bytes());
        }
        out
    }

    /// Build a minimal valid ELF64 little-endian file with `.shstrtab` and an
    /// optional `.gnu_debuglink` section.
    fn build_minimal_elf64(debuglink_payload: Option<&[u8]>) -> Vec<u8> {
        let mut shstrtab = vec![0u8];
        let shstrtab_name_off = shstrtab.len() as u32;
        shstrtab.extend_from_slice(b".shstrtab\0");
        let debuglink_name_off = shstrtab.len() as u32;
        if debuglink_payload.is_some() {
            shstrtab.extend_from_slice(b".gnu_debuglink\0");
        }

        let shnum: u16 = if debuglink_payload.is_some() { 3 } else { 2 };
        let shstrndx: u16 = 1;

        let mut buf = vec![0u8; 64];
        // e_ident: \x7fELF, ELFCLASS64 (2), ELFDATA2LSB (1), EV_CURRENT (1)
        buf[0..4].copy_from_slice(b"\x7fELF");
        buf[4] = 2;
        buf[5] = 1;
        buf[6] = 1;

        let shstrtab_off = buf.len() as u64;
        buf.extend_from_slice(&shstrtab);

        let debuglink_off = buf.len() as u64;
        let debuglink_len = debuglink_payload.map_or(0, |p| {
            buf.extend_from_slice(p);
            p.len() as u64
        });

        while buf.len() % 8 != 0 {
            buf.push(0);
        }
        let shoff = buf.len() as u64;

        // Write ELF64 header section-table fields.
        buf[40..48].copy_from_slice(&shoff.to_le_bytes());
        buf[58..60].copy_from_slice(&64u16.to_le_bytes()); // e_shentsize
        buf[60..62].copy_from_slice(&shnum.to_le_bytes()); // e_shnum
        buf[62..64].copy_from_slice(&shstrndx.to_le_bytes()); // e_shstrndx

        let push_shdr = |out: &mut Vec<u8>, name: u32, ty: u32, off: u64, size: u64| {
            let mut sh = [0u8; 64];
            sh[0..4].copy_from_slice(&name.to_le_bytes());
            sh[4..8].copy_from_slice(&ty.to_le_bytes());
            sh[24..32].copy_from_slice(&off.to_le_bytes());
            sh[32..40].copy_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&sh);
        };

        // Section 0: SHT_NULL
        push_shdr(&mut buf, 0, 0, 0, 0);
        // Section 1: .shstrtab (SHT_STRTAB = 3)
        push_shdr(&mut buf, shstrtab_name_off, 3, shstrtab_off, shstrtab.len() as u64);
        // Section 2 (optional): .gnu_debuglink (SHT_PROGBITS = 1)
        if debuglink_payload.is_some() {
            push_shdr(&mut buf, debuglink_name_off, 1, debuglink_off, debuglink_len);
        }

        buf
    }

    #[test]
    fn crc32_matches_ieee_standard_vector_and_streaming_file() {
        assert_eq!(gnu_debuglink_crc32(b""), 0x0000_0000);
        assert_eq!(gnu_debuglink_crc32(b"123456789"), 0xcbf4_3926);

        // Multi-chunk (>64 KiB) file CRC must match in-memory CRC bit-for-bit.
        let tmp = TempDir::new("crc");
        let p = tmp.path.join("blob.debug");
        let data: Vec<u8> = (0..150_000usize).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
        fs::write(&p, &data).unwrap();
        assert_eq!(gnu_debuglink_crc32_file(&p), Some(gnu_debuglink_crc32(&data)));
    }

    #[test]
    fn parse_gnu_debuglink_handles_all_alignments_endianness_and_rejects_bad_names() {
        for name in ["a", "ab", "abc", "abcd", "beichenmc.debug", "libfoo.so.1.debug"] {
            for le in [true, false] {
                let crc = 0x1234_5678u32;
                let raw = encode_debuglink_payload(name, crc, le);
                assert_eq!(
                    parse_gnu_debuglink(&raw, le),
                    Some((name.to_owned(), crc)),
                    "failed for name={name:?} le={le}"
                );
                // Truncating even one byte from the CRC must fail cleanly.
                assert_eq!(parse_gnu_debuglink(&raw[..raw.len() - 1], le), None);
            }
        }

        // Empty name, missing NUL, and path traversal attempts must all be rejected.
        assert_eq!(parse_gnu_debuglink(&[0, 0, 0, 0, 1, 2, 3, 4], true), None);
        assert_eq!(parse_gnu_debuglink(b"no-nul-here", true), None);
        for bad in ["../evil.debug", "sub/evil.debug", "/abs.debug", "..\\evil.debug", ".", ".."] {
            let raw = encode_debuglink_payload(bad, 0xdead_beef, true);
            assert_eq!(parse_gnu_debuglink(&raw, true), None, "must reject {bad:?}");
        }
    }

    #[test]
    fn resolve_debug_sidecar_follows_gnu_debuglink_and_verifies_crc() {
        let tmp = TempDir::new("elf");
        let debug_bytes = b"fake detached dwarf payload for beichenmc";
        let crc = gnu_debuglink_crc32(debug_bytes);

        let payload = encode_debuglink_payload("beichenmc.debug", crc, true);
        let elf = build_minimal_elf64(Some(&payload));

        let bin_path = tmp.path.join("beichenmc");
        let sibling_debug = tmp.path.join("beichenmc.debug");
        fs::write(&bin_path, &elf).unwrap();

        assert_eq!(
            read_gnu_debuglink(&bin_path),
            Some(("beichenmc.debug".to_owned(), crc))
        );

        // Missing sidecar -> None (clean fallback to binary `.symtab`).
        assert_eq!(resolve_debug_sidecar(&bin_path), None);

        // Matching sibling `.debug` -> resolved!
        fs::write(&sibling_debug, debug_bytes).unwrap();
        assert_eq!(resolve_debug_sidecar(&bin_path), Some(sibling_debug.clone()));

        // Stale / mismatched CRC sidecar -> rejected (returns None instead of stale DWARF).
        fs::write(&sibling_debug, b"stale build debuginfo").unwrap();
        assert_eq!(resolve_debug_sidecar(&bin_path), None);

        // Valid sidecar in `.debug/` subdirectory -> resolved!
        fs::remove_file(&sibling_debug).unwrap();
        let dot_debug_dir = tmp.path.join(".debug");
        fs::create_dir_all(&dot_debug_dir).unwrap();
        let subdir_debug = dot_debug_dir.join("beichenmc.debug");
        fs::write(&subdir_debug, debug_bytes).unwrap();
        assert_eq!(resolve_debug_sidecar(&bin_path), Some(subdir_debug));
    }

    #[test]
    fn resolve_debug_sidecar_falls_back_to_conventional_dot_debug_without_section() {
        let tmp = TempDir::new("fallback");
        let elf = build_minimal_elf64(None);
        let bin_path = tmp.path.join("libbeichen.so.1");
        let sibling_debug = tmp.path.join("libbeichen.so.1.debug");
        fs::write(&bin_path, &elf).unwrap();

        assert_eq!(read_gnu_debuglink(&bin_path), None);
        assert_eq!(resolve_debug_sidecar(&bin_path), None);

        fs::write(&sibling_debug, b"sidecar without gnu_debuglink").unwrap();
        assert_eq!(resolve_debug_sidecar(&bin_path), Some(sibling_debug));
    }

    #[test]
    fn resolve_debug_sidecar_rejects_traversal_in_gnu_debuglink() {
        let tmp = TempDir::new("traversal");
        let nested = tmp.path.join("bin");
        fs::create_dir_all(&nested).unwrap();

        let escape_bytes = b"outside debug file";
        let escape_path = tmp.path.join("escape.debug");
        fs::write(&escape_path, escape_bytes).unwrap();

        let bad_payload = encode_debuglink_payload("../escape.debug", gnu_debuglink_crc32(escape_bytes), true);
        let elf = build_minimal_elf64(Some(&bad_payload));
        let bin_path = nested.join("beichenmc");
        fs::write(&bin_path, &elf).unwrap();
        // Even if a sibling `beichenmc.debug` exists, a malformed `.gnu_debuglink` fails closed.
        fs::write(nested.join("beichenmc.debug"), escape_bytes).unwrap();

        assert_eq!(read_gnu_debuglink(&bin_path), None);
        assert_eq!(resolve_debug_sidecar(&bin_path), None);
    }
}
