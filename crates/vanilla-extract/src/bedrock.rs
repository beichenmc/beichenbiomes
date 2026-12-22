//! EULA-gated Bedrock Dedicated Server (BDS) extractor and canonical mapping archive generator.
//!
//! Downloads and SHA-256 verifies the pinned official Mojang BDS archive under explicit
//! Minecraft EULA acceptance, reads the locally extracted Java 26.3 data tables from
//! `./vanilla-data/data/` and `./vanilla-data/worldgen/`, and writes the versioned
//! binary mapping archive `./vanilla-data/bedrock/mappings.bin.zlib` (`BCBM` v1).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::{MOJANG_EULA_URL, Res, is_eula_accepted, optional_repo_root, resolve_default_out_dir, validate_version_id};

pub const DEFAULT_BEDROCK_VERSION: &str = "1.26.66.1";
pub const BCBM_MAGIC: &[u8; 4] = b"BCBM";
pub const BCBM_FORMAT_VERSION: u32 = 1;
pub const JAVA_PROTOCOL_VERSION: i32 = 779;
const BEDROCK_STAMP_FILE: &str = ".bedrock-assets-stamp.json";

const EMBEDDED_BEDROCK_1_26_66_1: &str = include_str!("../../../versions/bedrock/1.26.66.1.toml");

#[derive(Debug, Clone)]
pub struct BedrockExtractOptions {
    pub out_dir: PathBuf,
    pub version: String,
    pub accept_eula: bool,
    pub bds_zip: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
    pub capture_dir: Option<PathBuf>,
    pub no_download: bool,
    pub force: bool,
}

impl Default for BedrockExtractOptions {
    fn default() -> Self {
        Self {
            out_dir: PathBuf::from("vanilla-data"),
            version: DEFAULT_BEDROCK_VERSION.to_owned(),
            accept_eula: false,
            bds_zip: None,
            cache_dir: None,
            capture_dir: None,
            no_download: false,
            force: false,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BedrockVersionPin {
    pub id: String,
    pub game_version: String,
    pub protocol: i32,
    pub windows_zip_url: String,
    pub windows_zip_sha256: String,
    pub linux_zip_url: String,
    pub linux_zip_sha256: String,
    #[allow(dead_code)]
    pub default_transport: String,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct BedrockExtractStamp {
    version: String,
    game_version: String,
    protocol: i32,
    bds_zip_sha256: String,
    format_version: u32,
    has_live_capture: bool,
}

/// One Java BlockState -> Bedrock FNV-1a 32-bit runtime ID mapping entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockStateMapping {
    pub bedrock_runtime_id: u32,
    pub is_waterlogged: bool,
}

/// One Java Item -> Bedrock item mapping entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JavaItemMapping {
    pub network_id: i16,
    pub block_runtime_id: i32,
    pub component_based: bool,
    pub name: String,
}

/// One BDS `ItemRegistry` (`0xA2`) entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BdsItemRegistryEntry {
    pub name: String,
    pub runtime_id: i16,
    pub component_based: bool,
    pub version: i32,
}

/// One Java Biome -> Bedrock biome mapping entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BiomeMapping {
    pub java_name: String,
    pub bedrock_name: String,
    pub bedrock_id: u32,
}

/// Complete decoded `mappings.bin.zlib` (`BCBM` v1) archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BedrockMappingsArchive {
    pub format_version: u32,
    pub bedrock_protocol: i32,
    pub bedrock_version: String,
    pub java_protocol: i32,
    pub block_states: Vec<BlockStateMapping>,
    pub java_items: Vec<JavaItemMapping>,
    pub item_registry: Vec<BdsItemRegistryEntry>,
    pub entities: Vec<String>,
    pub biomes: Vec<BiomeMapping>,
    pub sounds: Vec<(String, String)>,
    pub particles: Vec<(String, String)>,
    pub mob_effects: Vec<(String, u32)>,
    pub block_entities: Vec<(String, String)>,
    pub biome_definition_list_blob: Vec<u8>,
    pub creative_content_blob: Vec<u8>,
    pub available_actor_identifiers_blob: Vec<u8>,
}

/// CLI entrypoint for `beichen-extract-vanilla extract-bedrock`.
pub fn cmd_extract_bedrock(repo_root: Option<&Path>, args: &[String]) -> Res<i32> {
    let mut opts = BedrockExtractOptions::default();
    let mut out_override: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--accept-eula" => opts.accept_eula = true,
            "--no-download" => opts.no_download = true,
            "--force" => opts.force = true,
            "--out" => {
                i += 1;
                out_override = Some(PathBuf::from(
                    args.get(i).ok_or("--out requires a directory path")?,
                ));
            }
            "--version" => {
                i += 1;
                opts.version = args
                    .get(i)
                    .ok_or("--version requires a BDS release id (e.g. 1.26.66.1)")?
                    .clone();
            }
            "--bds-zip" => {
                i += 1;
                opts.bds_zip = Some(PathBuf::from(
                    args.get(i).ok_or("--bds-zip requires a zip path")?,
                ));
            }
            "--cache-dir" => {
                i += 1;
                opts.cache_dir = Some(PathBuf::from(
                    args.get(i).ok_or("--cache-dir requires a directory path")?,
                ));
            }
            "--capture-dir" => {
                i += 1;
                opts.capture_dir = Some(PathBuf::from(
                    args.get(i).ok_or("--capture-dir requires a directory path")?,
                ));
            }
            "-h" | "--help" => {
                eprintln!(
                    "USAGE:\n\
                     \tcargo run -p beichen-vanilla-extract -- extract-bedrock --accept-eula [OPTIONS]\n\
                     \n\
                     OPTIONS:\n\
                     \t--accept-eula          Confirm acceptance of the Minecraft EULA ({MOJANG_EULA_URL})\n\
                     \t--out <dir>            Output directory for runtime assets (default: ./vanilla-data)\n\
                     \t--version <id>         BDS version pin under versions/bedrock/<id>.toml (default: {DEFAULT_BEDROCK_VERSION})\n\
                     \t--bds-zip <path>       Use an existing official BDS zip (SHA-256 verified)\n\
                     \t--cache-dir <path>     Cache directory for BDS zip and captures\n\
                     \t--capture-dir <path>   Directory containing live BDS packet captures\n\
                     \t--no-download          Fail instead of downloading the official BDS zip\n\
                     \t--force                Regenerate mappings.bin.zlib even if up to date\n"
                );
                return Ok(2);
            }
            other => return Err(format!("unknown extract-bedrock option '{other}'")),
        }
        i += 1;
    }

    opts.out_dir = resolve_default_out_dir(repo_root, out_override);

    let eula_root = repo_root.unwrap_or_else(|| Path::new("."));
    if !is_eula_accepted(eula_root, opts.accept_eula) {
        eprintln!(
            "Minecraft EULA acceptance is required before downloading or extracting\n\
             official Minecraft Bedrock Dedicated Server data.\n\
             \n\
             Please read the Minecraft End User License Agreement:\n\
               {MOJANG_EULA_URL}\n\
             \n\
             To confirm your agreement, re-run with one of:\n\
               - --accept-eula\n\
               - BEICHEN_ACCEPT_EULA=1\n\
               - eula=true in eula.txt"
        );
        return Ok(1);
    }
    opts.accept_eula = true;

    extract_bedrock_to_runtime_dir_with_repo(repo_root, &opts)?;
    Ok(0)
}

/// Public library entrypoint for `beichenmc --extract-bedrock --accept-eula`.
pub fn extract_bedrock_to_runtime_dir(opts: &BedrockExtractOptions) -> Res<()> {
    let repo = optional_repo_root();
    extract_bedrock_to_runtime_dir_with_repo(repo.as_deref(), opts)
}

fn load_bedrock_version_pin(repo_root: Option<&Path>, version_id: &str) -> Res<BedrockVersionPin> {
    validate_version_id(version_id)?;
    let candidates: Vec<PathBuf> = [
        repo_root.map(|r| r.join("versions/bedrock").join(format!("{version_id}.toml"))),
        Some(PathBuf::from("versions/bedrock").join(format!("{version_id}.toml"))),
    ]
    .into_iter()
    .flatten()
    .collect();
    for pin_path in &candidates {
        if pin_path.is_file() {
            let text = fs::read_to_string(pin_path)
                .map_err(|e| format!("reading {}: {e}", pin_path.display()))?;
            let pin: BedrockVersionPin = toml::from_str(&text)
                .map_err(|e| format!("parsing {}: {e}", pin_path.display()))?;
            if pin.id != version_id {
                return Err(format!(
                    "{}: pin id '{}' != requested '{}'",
                    pin_path.display(),
                    pin.id,
                    version_id
                ));
            }
            return Ok(pin);
        }
    }
    if version_id == DEFAULT_BEDROCK_VERSION {
        let pin: BedrockVersionPin = toml::from_str(EMBEDDED_BEDROCK_1_26_66_1)
            .map_err(|e| format!("parsing embedded versions/bedrock/1.26.66.1.toml: {e}"))?;
        return Ok(pin);
    }
    Err(format!("missing Bedrock version pin versions/bedrock/{version_id}.toml"))
}

fn resolve_bedrock_cache_dir(repo_root: Option<&Path>, opts: &BedrockExtractOptions) -> PathBuf {
    if let Some(ref d) = opts.cache_dir {
        return d.clone();
    }
    if let Some(root) = repo_root {
        let local = root.join(".vanilla-cache/bedrock");
        if local.is_dir() {
            return local;
        }
        // In a sibling git worktree, reuse the primary repo's `.vanilla-cache/bedrock` if present.
        if let Some(parent) = root.parent() {
            let shared = parent.join("beichenmc/.vanilla-cache/bedrock");
            if shared.is_dir() {
                return shared;
            }
        }
        return local;
    }
    opts.out_dir.join(".cache/bedrock")
}

fn sha256_file(path: &Path) -> Res<String> {
    let mut f = fs::File::open(path).map_err(|e| format!("opening {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("reading {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn verify_sha256(path: &Path, expected: &str) -> Res<()> {
    let got = sha256_file(path)?;
    if got.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err(format!(
            "{}: SHA-256 mismatch (got {got}, expected {expected})",
            path.display()
        ))
    }
}

fn download_and_verify_sha256(url: &str, dest: &Path, expected_sha256: &str) -> Res<()> {
    let part = PathBuf::from(format!("{}.part", dest.display()));
    let status = Command::new("curl")
        .args(["-fsSL", "-A", "BeichenMC-Extractor/1.0", "-o"])
        .arg(&part)
        .arg(url)
        .status()
        .map_err(|e| format!("spawning curl: {e}"))?;
    if !status.success() {
        let _ = fs::remove_file(&part);
        return Err(format!("curl {url} failed with {status}"));
    }
    if let Err(e) = verify_sha256(&part, expected_sha256) {
        let _ = fs::remove_file(&part);
        return Err(e);
    }
    fs::rename(&part, dest).map_err(|e| format!("rename {}: {e}", part.display()))
}

fn extract_bedrock_to_runtime_dir_with_repo(
    repo_root: Option<&Path>,
    opts: &BedrockExtractOptions,
) -> Res<()> {
    let eula_root = repo_root.unwrap_or_else(|| Path::new("."));
    if !is_eula_accepted(eula_root, opts.accept_eula) {
        return Err(format!(
            "Minecraft EULA acceptance is required ({MOJANG_EULA_URL}). Pass --accept-eula, set BEICHEN_ACCEPT_EULA=1, or set eula=true in eula.txt."
        ));
    }

    let pin = load_bedrock_version_pin(repo_root, &opts.version)?;
    let out_dir = &opts.out_dir;
    let bedrock_out = out_dir.join("bedrock");
    fs::create_dir_all(&bedrock_out)
        .map_err(|e| format!("creating {}: {e}", bedrock_out.display()))?;

    let (platform_tag, zip_url, zip_sha256) = if cfg!(windows) {
        ("win", pin.windows_zip_url.as_str(), pin.windows_zip_sha256.as_str())
    } else {
        ("linux", pin.linux_zip_url.as_str(), pin.linux_zip_sha256.as_str())
    };

    let cache_dir = resolve_bedrock_cache_dir(repo_root, opts);
    fs::create_dir_all(&cache_dir)
        .map_err(|e| format!("creating {}: {e}", cache_dir.display()))?;

    let capture_dir = opts
        .capture_dir
        .clone()
        .unwrap_or_else(|| cache_dir.join("probe-capture"));
    let has_live_capture = capture_dir.join("item_registry.raw").is_file()
        || capture_dir.join("items.json").is_file();

    let archive_path = bedrock_out.join("mappings.bin.zlib");
    let stamp_path = bedrock_out.join(BEDROCK_STAMP_FILE);
    let wanted_stamp = BedrockExtractStamp {
        version: pin.id.clone(),
        game_version: pin.game_version.clone(),
        protocol: pin.protocol,
        bds_zip_sha256: zip_sha256.to_owned(),
        format_version: BCBM_FORMAT_VERSION,
        has_live_capture,
    };

    if !opts.force
        && archive_path.is_file()
        && let Ok(text) = fs::read_to_string(&stamp_path)
        && let Ok(existing) = serde_json::from_str::<BedrockExtractStamp>(&text)
        && existing == wanted_stamp
    {
        println!(
            "Bedrock {} (protocol {}) mappings at {} are already up to date (use --force to regenerate).",
            pin.id,
            pin.protocol,
            archive_path.display()
        );
        return Ok(());
    }

    // 1. Verify or download the official Mojang BDS zip.
    let cached_zip = cache_dir.join(format!("bedrock-server-{}-{platform_tag}.zip", pin.id));
    if let Some(ref src_zip) = opts.bds_zip {
        verify_sha256(src_zip, zip_sha256)?;
        if src_zip != &cached_zip {
            fs::copy(src_zip, &cached_zip).map_err(|e| format!("copy bds zip: {e}"))?;
        }
    } else if cached_zip.is_file() {
        verify_sha256(&cached_zip, zip_sha256)?;
    } else {
        if opts.no_download {
            return Err(format!(
                "official BDS zip not found at {} (--no-download set)",
                cached_zip.display()
            ));
        }
        println!(
            "Downloading official Mojang BDS {} ({platform_tag}) from minecraft.net...",
            pin.id
        );
        download_and_verify_sha256(zip_url, &cached_zip, zip_sha256)?;
    }

    // 2. Ensure Java 26.3 extracted tables exist in out_dir/data/.
    let data_dir = out_dir.join("data");
    for req in ["blocks.json", "items.json", "entities.json", "registries.json"] {
        if !data_dir.join(req).is_file() {
            return Err(format!(
                "missing Java runtime data {} — run `cargo run -p beichen-vanilla-extract -- extract --accept-eula --out {}` first",
                data_dir.join(req).display(),
                out_dir.display()
            ));
        }
    }

    println!(
        "[1/6] Loading BDS {} (protocol {}) item registry & blobs...",
        pin.id, pin.protocol
    );
    let item_registry = load_bds_item_registry(&capture_dir)?;
    let biome_definition_list_blob = load_or_default_blob(
        &capture_dir.join("biome_definition_list.raw"),
        &[0u8, 0u8], // empty BiomeDefinitionList (0 defs, 0 strings)
    );
    let creative_content_blob = load_or_default_blob(
        &capture_dir.join("creative_content.raw"),
        &[0u8, 0u8], // empty CreativeContent (0 groups, 0 items)
    );
    let available_actor_identifiers_blob = load_or_default_blob(
        &capture_dir.join("available_actor_identifiers.raw"),
        &[0x0A, 0x00, 0x00], // empty Network LE-NBT root compound
    );

    println!("[2/6] Building Java 26.4.1 BlockState -> Bedrock FNV-1a 32-bit runtime ID table...");
    let (block_states, default_block_hashes, block_coverage) =
        build_block_state_table(&data_dir, &item_registry)?;

    println!("[3/6] Building Java 26.4.1 Item -> Bedrock ItemRegistry table...");
    let (java_items, final_item_registry, item_matched) = build_item_table(
        &data_dir,
        &item_registry,
        &default_block_hashes,
        &creative_content_blob,
    )?;

    println!("[4/6] Building Java 26.4.1 EntityType -> Bedrock actor identifier table...");
    let entities = build_entity_table(&data_dir)?;

    println!("[5/6] Building Java 26.4.1 Biome, Sound, Particle, MobEffect, and BlockEntity tables...");
    let biomes = build_biome_table(out_dir)?;
    let (sounds, particles, mob_effects, block_entities) = build_registry_tables(&data_dir)?;

    let archive = BedrockMappingsArchive {
        format_version: BCBM_FORMAT_VERSION,
        bedrock_protocol: pin.protocol,
        bedrock_version: pin.game_version.clone(),
        java_protocol: JAVA_PROTOCOL_VERSION,
        block_states,
        java_items,
        item_registry: final_item_registry,
        entities,
        biomes,
        sounds,
        particles,
        mob_effects,
        block_entities,
        biome_definition_list_blob,
        creative_content_blob,
        available_actor_identifiers_blob,
    };

    println!("[6/6] Compressing and writing {}...", archive_path.display());
    let compressed = archive.encode_zlib()?;
    fs::write(&archive_path, &compressed)
        .map_err(|e| format!("writing {}: {e}", archive_path.display()))?;

    let stamp_json = serde_json::to_string_pretty(&wanted_stamp)
        .map_err(|e| format!("serializing stamp: {e}"))?;
    fs::write(&stamp_path, format!("{stamp_json}\n"))
        .map_err(|e| format!("writing {}: {e}", stamp_path.display()))?;

    println!(
        "Done! Generated {} ({} bytes compressed) for BDS {} (protocol {}):\n\
         \tBlockStates: {} (100.0% mapped, {} waterlogged)\n\
         \tJava Items:  {}/{} ({:.1}% matched against {} BDS ItemRegistry entries)\n\
         \tEntities:    {} (100.0% mapped)\n\
         \tBiomes:      {} (100.0% mapped)\n\
         \tSounds:      {}, Particles: {}, MobEffects: {}, BlockEntities: {}\n\
         \tRaw blobs:   biomes={} B, creative={} B, actors={} B",
        archive_path.display(),
        compressed.len(),
        pin.id,
        pin.protocol,
        archive.block_states.len(),
        block_coverage.waterlogged_count,
        item_matched,
        archive.java_items.len(),
        100.0 * (item_matched as f64) / (archive.java_items.len().max(1) as f64),
        archive.item_registry.len(),
        archive.entities.len(),
        archive.biomes.len(),
        archive.sounds.len(),
        archive.particles.len(),
        archive.mob_effects.len(),
        archive.block_entities.len(),
        archive.biome_definition_list_blob.len(),
        archive.creative_content_blob.len(),
        archive.available_actor_identifiers_blob.len(),
    );
    Ok(())
}

fn load_or_default_blob(path: &Path, fallback: &[u8]) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|_| fallback.to_vec())
}

#[derive(Deserialize)]
struct CapturedItemJson {
    name: String,
    runtime_id: i16,
    component_based: bool,
    #[serde(default)]
    version: i32,
}

fn load_bds_item_registry(capture_dir: &Path) -> Res<Vec<BdsItemRegistryEntry>> {
    let raw_path = capture_dir.join("item_registry.raw");
    if raw_path.is_file() {
        let raw = fs::read(&raw_path)
            .map_err(|e| format!("reading {}: {e}", raw_path.display()))?;
        if let Ok(entries) = decode_bds_item_registry_raw(&raw)
            && !entries.is_empty()
        {
            return Ok(entries);
        }
    }
    let json_path = capture_dir.join("items.json");
    if json_path.is_file() {
        let text = fs::read_to_string(&json_path)
            .map_err(|e| format!("reading {}: {e}", json_path.display()))?;
        let parsed: Vec<CapturedItemJson> = serde_json::from_str(&text)
            .map_err(|e| format!("parsing {}: {e}", json_path.display()))?;
        return Ok(parsed
            .into_iter()
            .map(|e| BdsItemRegistryEntry {
                name: e.name,
                runtime_id: e.runtime_id,
                component_based: e.component_based,
                version: e.version,
            })
            .collect());
    }
    Ok(Vec::new())
}

/// Decode a raw Bedrock `ItemRegistry` (`0xA2`) packet body directly in pure Rust.
fn decode_bds_item_registry_raw(data: &[u8]) -> Res<Vec<BdsItemRegistryEntry>> {
    let mut pos = 0usize;
    let count = read_var_u32(data, &mut pos)? as usize;
    let mut out = Vec::with_capacity(count.min(8192));
    for _ in 0..count {
        let name = read_var_str(data, &mut pos)?;
        if pos + 3 > data.len() {
            return Err("truncated ItemRegistry entry".into());
        }
        let runtime_id = i16::from_le_bytes([data[pos], data[pos + 1]]);
        pos += 2;
        let component_based = data[pos] != 0;
        pos += 1;
        let version = read_var_i32(data, &mut pos)?;
        // Skip Network LE-VarInt NBT root compound attached to this item entry.
        skip_network_nbt_root(data, &mut pos)?;
        out.push(BdsItemRegistryEntry {
            name,
            runtime_id,
            component_based,
            version,
        });
    }
    Ok(out)
}

fn read_var_u32(data: &[u8], pos: &mut usize) -> Res<u32> {
    let mut val = 0u32;
    let mut shift = 0u32;
    loop {
        let b = *data.get(*pos).ok_or("unexpected EOF in varu32")?;
        *pos += 1;
        val |= u32::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Ok(val);
        }
        shift += 7;
        if shift >= 35 {
            return Err("varu32 overflow".into());
        }
    }
}

fn read_var_i32(data: &[u8], pos: &mut usize) -> Res<i32> {
    let u = read_var_u32(data, pos)?;
    Ok(((u >> 1) as i32) ^ (-((u & 1) as i32)))
}

fn read_var_u64(data: &[u8], pos: &mut usize) -> Res<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    loop {
        let b = *data.get(*pos).ok_or("unexpected EOF in varu64")?;
        *pos += 1;
        val |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Ok(val);
        }
        shift += 7;
        if shift >= 70 {
            return Err("varu64 overflow".into());
        }
    }
}

fn read_var_str(data: &[u8], pos: &mut usize) -> Res<String> {
    let len = read_var_u32(data, pos)? as usize;
    let end = pos.checked_add(len).ok_or("string length overflow")?;
    let slice = data.get(*pos..end).ok_or("truncated var string")?;
    *pos = end;
    std::str::from_utf8(slice)
        .map(str::to_owned)
        .map_err(|_| "invalid UTF-8 in var string".into())
}

fn skip_network_nbt_root(data: &[u8], pos: &mut usize) -> Res<()> {
    let tid = *data.get(*pos).ok_or("EOF in NBT root")?;
    *pos += 1;
    if tid == 0 {
        return Ok(());
    }
    if tid != 10 {
        return Err(format!("unexpected NBT root tag {tid}"));
    }
    let _name = read_var_str(data, pos)?;
    skip_network_nbt_compound(data, pos, 0)
}

fn skip_network_nbt_compound(data: &[u8], pos: &mut usize, depth: usize) -> Res<()> {
    if depth > 64 {
        return Err("NBT depth limit".into());
    }
    loop {
        let tid = *data.get(*pos).ok_or("EOF in NBT compound")?;
        *pos += 1;
        if tid == 0 {
            return Ok(());
        }
        let _key = read_var_str(data, pos)?;
        skip_network_nbt_payload(data, pos, tid, depth + 1)?;
    }
}

fn skip_network_nbt_payload(data: &[u8], pos: &mut usize, tid: u8, depth: usize) -> Res<()> {
    match tid {
        1 => *pos += 1,
        2 => *pos += 2,
        3 => {
            let _ = read_var_i32(data, pos)?;
        }
        4 => {
            let _ = read_var_u64(data, pos)?;
        }
        5 => *pos += 4,
        6 => *pos += 8,
        7 => {
            let len = read_var_i32(data, pos)?.max(0) as usize;
            *pos += len;
        }
        8 => {
            let _ = read_var_str(data, pos)?;
        }
        9 => {
            let elem_id = *data.get(*pos).ok_or("EOF in NBT list")?;
            *pos += 1;
            let len = read_var_i32(data, pos)?.max(0) as usize;
            for _ in 0..len {
                skip_network_nbt_payload(data, pos, elem_id, depth + 1)?;
            }
        }
        10 => skip_network_nbt_compound(data, pos, depth + 1)?,
        11 => {
            let len = read_var_i32(data, pos)?.max(0) as usize;
            for _ in 0..len {
                let _ = read_var_i32(data, pos)?;
            }
        }
        12 => {
            let len = read_var_i32(data, pos)?.max(0) as usize;
            for _ in 0..len {
                let _ = read_var_u64(data, pos)?;
            }
        }
        other => return Err(format!("unknown NBT tag {other}")),
    }
    if *pos > data.len() {
        return Err("NBT read past EOF".into());
    }
    Ok(())
}

// ============================================================================
// Bedrock Disk LE-NBT + FNV-1a 32-bit Block State Hashing
// ============================================================================

#[derive(Debug, Clone)]
pub enum BedrockNbtVal {
    Byte(u8),
    Int(i32),
    Str(String),
}

/// Compute Bedrock's canonical FNV-1a 32-bit block-state runtime hash (`block_network_ids_hashed`).
pub fn bedrock_block_state_hash(bedrock_name: &str, states: &BTreeMap<&str, BedrockNbtVal>) -> u32 {
    if bedrock_name == "minecraft:unknown" {
        return (-2i32) as u32;
    }
    let mut buf = Vec::with_capacity(96);
    // Root Compound with empty name
    buf.push(10);
    buf.extend_from_slice(&0u16.to_le_bytes());

    // Entry 1: "name" (TAG_STRING = 8)
    buf.push(8);
    write_disk_str(&mut buf, "name");
    write_disk_str(&mut buf, bedrock_name);

    // Entry 2: "states" (TAG_COMPOUND = 10, keys already sorted in BTreeMap)
    buf.push(10);
    write_disk_str(&mut buf, "states");
    for (k, v) in states {
        match v {
            BedrockNbtVal::Byte(b) => {
                buf.push(1);
                write_disk_str(&mut buf, k);
                buf.push(*b);
            }
            BedrockNbtVal::Int(i) => {
                buf.push(3);
                write_disk_str(&mut buf, k);
                buf.extend_from_slice(&i.to_le_bytes());
            }
            BedrockNbtVal::Str(s) => {
                buf.push(8);
                write_disk_str(&mut buf, k);
                write_disk_str(&mut buf, s);
            }
        }
    }
    buf.push(0); // end "states"
    buf.push(0); // end root

    fnv1a_32(&buf)
}

fn write_disk_str(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u16).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
}

fn fnv1a_32(data: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for &b in data {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

// ============================================================================
// Block State Translation (Java 26.3 -> Bedrock 1.26.66)
// ============================================================================

struct BlockCoverage {
    waterlogged_count: usize,
}

#[derive(Deserialize)]
struct JavaBlocksFile {
    blocks: Vec<JavaBlockDef>,
    states: Vec<Vec<Value>>,
}

#[derive(Deserialize)]
struct JavaBlockDef {
    name: String,
    property_keys: Vec<String>,
    property_values: Vec<Vec<String>>,
    state_min: usize,
    state_max: usize,
    default_state: usize,
}

fn build_block_state_table(
    data_dir: &Path,
    captured_registry: &[BdsItemRegistryEntry],
) -> Res<(Vec<BlockStateMapping>, HashMap<String, u32>, BlockCoverage)> {
    let text = fs::read_to_string(data_dir.join("blocks.json"))
        .map_err(|e| format!("reading blocks.json: {e}"))?;
    let parsed: JavaBlocksFile =
        serde_json::from_str(&text).map_err(|e| format!("parsing blocks.json: {e}"))?;

    let known_bds_names: std::collections::HashSet<&str> =
        captured_registry.iter().map(|e| e.name.as_str()).collect();
    let validate_bds_names = !known_bds_names.is_empty();
    let mut unvalidated_blocks: Vec<(String, String)> = Vec::new();

    let total_states = parsed.states.len();
    let default_stone = bedrock_block_state_hash("minecraft:stone", &BTreeMap::new());
    let mut table = vec![
        BlockStateMapping {
            bedrock_runtime_id: default_stone,
            is_waterlogged: false,
        };
        total_states
    ];
    let mut default_block_hashes = HashMap::with_capacity(parsed.blocks.len());
    let mut waterlogged_count = 0usize;

    for block in &parsed.blocks {
        if validate_bds_names {
            let short = block.name.strip_prefix("minecraft:").unwrap_or(&block.name);
            let mapped = if short.ends_with("_slab") {
                map_slab_block_name(short, false)
            } else {
                map_java_block_name(&block.name)
            };
            if !known_bds_names.contains(mapped.as_str())
                && !is_known_bds_placed_only_block(&mapped)
            {
                unvalidated_blocks.push((block.name.clone(), mapped));
            }
        }
        for state_id in block.state_min..=block.state_max {
            if state_id >= total_states {
                continue;
            }
            let mut props: Vec<(&str, &str)> = Vec::with_capacity(block.property_keys.len());
            if let Some(prop_vals) = parsed.states[state_id].first().and_then(Value::as_array) {
                for (k_idx, val_entry) in prop_vals.iter().enumerate() {
                    if let Some(key) = block.property_keys.get(k_idx) {
                        if let Some(s) = val_entry.as_str() {
                            props.push((key.as_str(), s));
                        } else if let Some(v_idx) = val_entry.as_u64().map(|v| v as usize)
                            && let Some(vals) = block.property_values.get(k_idx)
                            && let Some(s) = vals.get(v_idx)
                        {
                            props.push((key.as_str(), s.as_str()));
                        }
                    }
                }
            }
            let mapping = translate_java_block_state(&block.name, &props);
            if mapping.is_waterlogged {
                waterlogged_count += 1;
            }
            table[state_id] = mapping;
            if state_id == block.default_state {
                default_block_hashes.insert(block.name.clone(), mapping.bedrock_runtime_id);
            }
        }
    }

    if !unvalidated_blocks.is_empty() {
        let preview: Vec<String> = unvalidated_blocks
            .iter()
            .take(12)
            .map(|(j, b)| format!("{j} -> {b}"))
            .collect();
        return Err(format!(
            "{} Java block(s) mapped to Bedrock identifiers absent from captured BDS palette/ItemRegistry: {}",
            unvalidated_blocks.len(),
            preview.join(", ")
        ));
    }

    Ok((table, default_block_hashes, BlockCoverage { waterlogged_count }))
}

fn is_known_bds_placed_only_block(bedrock_name: &str) -> bool {
    let short = bedrock_name.strip_prefix("minecraft:").unwrap_or(bedrock_name);
    short.ends_with("_double_slab")
        || short.ends_with("_standing_sign")
        || short.ends_with("_wall_sign")
        || short.ends_with("_hanging_sign")
        || short.ends_with("_candle_cake")
        || short.ends_with("_head")
        || short.ends_with("_skull")
        || short.starts_with("light_block_")
        || matches!(
            short,
            "air"
                | "water"
                | "flowing_water"
                | "lava"
                | "flowing_lava"
                | "fire"
                | "soul_fire"
                | "portal"
                | "end_portal"
                | "end_gateway"
                | "piston_arm_collision"
                | "sticky_piston_arm_collision"
                | "moving_block"
                | "bed"
                | "standing_sign"
                | "wall_sign"
                | "standing_banner"
                | "wall_banner"
                | "flower_pot"
                | "cake"
                | "candle_cake"
                | "reeds"
                | "beetroot"
                | "wheat"
                | "carrots"
                | "potatoes"
                | "nether_wart"
                | "melon_stem"
                | "pumpkin_stem"
                | "torchflower_crop"
                | "pitcher_crop"
                | "cocoa"
                | "sweet_berry_bush"
                | "cave_vines"
                | "cave_vines_body_with_berries"
                | "cave_vines_head_with_berries"
                | "kelp"
                | "bubble_column"
                | "powder_snow"
                | "trip_wire"
                | "redstone_wire"
                | "unpowered_repeater"
                | "powered_repeater"
                | "unpowered_comparator"
                | "powered_comparator"
                | "unlit_redstone_torch"
                | "lit_redstone_lamp"
                | "lit_furnace"
                | "lit_blast_furnace"
                | "lit_smoker"
                | "lit_redstone_ore"
                | "lit_deepslate_redstone_ore"
                | "cauldron"
                | "brewing_stand"
                | "campfire"
                | "soul_campfire"
                | "hopper"
                | "wooden_door"
                | "iron_door"
                | "spruce_door"
                | "birch_door"
                | "jungle_door"
                | "acacia_door"
                | "dark_oak_door"
                | "crimson_door"
                | "warped_door"
                | "mangrove_door"
                | "bamboo_door"
                | "cherry_door"
                | "pale_oak_door"
                | "copper_door"
                | "exposed_copper_door"
                | "weathered_copper_door"
                | "oxidized_copper_door"
                | "waxed_copper_door"
                | "waxed_exposed_copper_door"
                | "waxed_weathered_copper_door"
                | "waxed_oxidized_copper_door"
                | "bamboo_sapling"
                | "bamboo"
                | "frame"
                | "glow_frame"
                | "nether_sprouts"
                | "iron_chain"
                | "chain"
                | "frosted_ice"
                | "snow_layer"
                | "end_rod"
                | "skull"
                | "calibrated_sculk_sensor"
        )
}

fn prop_val<'a>(props: &[(&'a str, &'a str)], key: &str) -> Option<&'a str> {
    props.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

fn translate_java_block_state(java_name: &str, props: &[(&str, &str)]) -> BlockStateMapping {
    let is_waterlogged = prop_val(props, "waterlogged") == Some("true")
        || matches!(
            java_name,
            "minecraft:seagrass"
                | "minecraft:tall_seagrass"
                | "minecraft:kelp"
                | "minecraft:kelp_plant"
                | "minecraft:bubble_column"
        );
    let mut states: BTreeMap<&str, BedrockNbtVal> = BTreeMap::new();
    let short = java_name.strip_prefix("minecraft:").unwrap_or(java_name);

    // 0. Implicitly waterlogged underwater blocks requiring canonical Bedrock properties.
    match short {
        "seagrass" => {
            states.insert("sea_grass_type", BedrockNbtVal::Str("default".to_owned()));
            return BlockStateMapping {
                bedrock_runtime_id: bedrock_block_state_hash("minecraft:seagrass", &states),
                is_waterlogged: true,
            };
        }
        "tall_seagrass" => {
            let kind = if prop_val(props, "half") == Some("upper") {
                "double_top"
            } else {
                "double_bot"
            };
            states.insert("sea_grass_type", BedrockNbtVal::Str(kind.to_owned()));
            return BlockStateMapping {
                bedrock_runtime_id: bedrock_block_state_hash("minecraft:seagrass", &states),
                is_waterlogged: true,
            };
        }
        "kelp" => {
            let age = prop_val(props, "age")
                .and_then(|v| v.parse::<i32>().ok())
                .unwrap_or(0)
                .clamp(0, 25);
            states.insert("kelp_age", BedrockNbtVal::Int(age));
            return BlockStateMapping {
                bedrock_runtime_id: bedrock_block_state_hash("minecraft:kelp", &states),
                is_waterlogged: true,
            };
        }
        "kelp_plant" => {
            states.insert("kelp_age", BedrockNbtVal::Int(0));
            return BlockStateMapping {
                bedrock_runtime_id: bedrock_block_state_hash("minecraft:kelp", &states),
                is_waterlogged: true,
            };
        }
        "bubble_column" => {
            let drag = u8::from(prop_val(props, "drag") == Some("true"));
            states.insert("drag_down", BedrockNbtVal::Byte(drag));
            return BlockStateMapping {
                bedrock_runtime_id: bedrock_block_state_hash("minecraft:bubble_column", &states),
                is_waterlogged: true,
            };
        }
        _ => {}
    }

    // 1. Slabs: double slab uses a separate Bedrock block identifier and still carries minecraft:vertical_half="bottom".
    if short.ends_with("_slab") {
        let slab_type = prop_val(props, "type").unwrap_or("bottom");
        let bedrock_name = map_slab_block_name(short, slab_type == "double");
        let vhalf = if slab_type == "top" { "top" } else { "bottom" };
        states.insert("minecraft:vertical_half", BedrockNbtVal::Str(vhalf.to_owned()));
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash(&bedrock_name, &states),
            is_waterlogged,
        };
    }

    // 2. Stairs: weirdo_direction (0=east,1=west,2=south,3=north) + upside_down_bit + minecraft:corner (1.26+).
    if short.ends_with("_stairs") {
        let bedrock_name = map_java_block_name(java_name);
        let dir = match prop_val(props, "facing").unwrap_or("east") {
            "east" => 0,
            "west" => 1,
            "south" => 2,
            "north" => 3,
            _ => 0,
        };
        let upside_down = u8::from(prop_val(props, "half") == Some("top"));
        let corner = match prop_val(props, "shape").unwrap_or("straight") {
            "inner_left" => "inner_left",
            "inner_right" => "inner_right",
            "outer_left" => "outer_left",
            "outer_right" => "outer_right",
            _ => "none",
        };
        states.insert("weirdo_direction", BedrockNbtVal::Int(dir));
        states.insert("upside_down_bit", BedrockNbtVal::Byte(upside_down));
        states.insert("minecraft:corner", BedrockNbtVal::Str(corner.to_owned()));
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash(&bedrock_name, &states),
            is_waterlogged,
        };
    }

    // 3. Doors: minecraft:cardinal_direction + open_bit + upper_block_bit + door_hinge_bit.
    if short.ends_with("_door") {
        let bedrock_name = map_java_block_name(java_name);
        let facing = prop_val(props, "facing").unwrap_or("north");
        states.insert("minecraft:cardinal_direction", BedrockNbtVal::Str(facing.to_owned()));
        states.insert("open_bit", BedrockNbtVal::Byte(u8::from(prop_val(props, "open") == Some("true"))));
        states.insert("upper_block_bit", BedrockNbtVal::Byte(u8::from(prop_val(props, "half") == Some("upper"))));
        states.insert("door_hinge_bit", BedrockNbtVal::Byte(u8::from(prop_val(props, "hinge") == Some("right"))));
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash(&bedrock_name, &states),
            is_waterlogged,
        };
    }

    // 4. Trapdoors: direction (0=east,1=west,2=south,3=north) + upside_down_bit + open_bit.
    if short.ends_with("_trapdoor") {
        let bedrock_name = map_java_block_name(java_name);
        let dir = match prop_val(props, "facing").unwrap_or("north") {
            "east" => 0,
            "west" => 1,
            "south" => 2,
            "north" => 3,
            _ => 0,
        };
        states.insert("direction", BedrockNbtVal::Int(dir));
        states.insert("upside_down_bit", BedrockNbtVal::Byte(u8::from(prop_val(props, "half") == Some("top"))));
        states.insert("open_bit", BedrockNbtVal::Byte(u8::from(prop_val(props, "open") == Some("true"))));
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash(&bedrock_name, &states),
            is_waterlogged,
        };
    }

    // 5. Fence gates: minecraft:cardinal_direction + in_wall_bit + open_bit.
    if short.ends_with("_fence_gate") {
        let bedrock_name = map_java_block_name(java_name);
        let facing = prop_val(props, "facing").unwrap_or("south");
        states.insert("minecraft:cardinal_direction", BedrockNbtVal::Str(facing.to_owned()));
        states.insert("in_wall_bit", BedrockNbtVal::Byte(u8::from(prop_val(props, "in_wall") == Some("true"))));
        states.insert("open_bit", BedrockNbtVal::Byte(u8::from(prop_val(props, "open") == Some("true"))));
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash(&bedrock_name, &states),
            is_waterlogged,
        };
    }

    // 6. Walls: wall_connection_type_{north,south,east,west} + wall_post_bit.
    if short.ends_with("_wall") {
        let bedrock_name = map_java_block_name(java_name);
        for (jkey, bkey) in [
            ("north", "wall_connection_type_north"),
            ("south", "wall_connection_type_south"),
            ("east", "wall_connection_type_east"),
            ("west", "wall_connection_type_west"),
        ] {
            let v = match prop_val(props, jkey).unwrap_or("none") {
                "low" => "short",
                "tall" => "tall",
                _ => "none",
            };
            states.insert(bkey, BedrockNbtVal::Str(v.to_owned()));
        }
        states.insert("wall_post_bit", BedrockNbtVal::Byte(u8::from(prop_val(props, "up") != Some("false"))));
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash(&bedrock_name, &states),
            is_waterlogged,
        };
    }

    // 7. Logs / woods / pillars / stems / hyphae / basalt / hay / bone / chain / deepslate / mud_bricks.
    if let Some(axis) = prop_val(props, "axis") {
        let bedrock_name = map_java_block_name(java_name);
        if short == "nether_portal" {
            states.insert("portal_axis", BedrockNbtVal::Str(axis.to_owned()));
        } else {
            states.insert("pillar_axis", BedrockNbtVal::Str(axis.to_owned()));
            if matches!(short, "hay_block" | "bone_block") {
                states.insert("deprecated", BedrockNbtVal::Int(0));
            } else if short == "creaking_heart" {
                let state = prop_val(props, "creaking_heart_state").unwrap_or("uprooted");
                states.insert(
                    "creaking_heart_state",
                    BedrockNbtVal::Str(state.to_owned()),
                );
                states.insert(
                    "natural",
                    BedrockNbtVal::Byte(u8::from(prop_val(props, "natural") == Some("true"))),
                );
            }
        }
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash(&bedrock_name, &states),
            is_waterlogged,
        };
    }

    // 8. Snow layers (`minecraft:snow` -> `minecraft:snow_layer` with `height` 0..7 + `covered_bit`).
    if short == "snow" {
        let layers = prop_val(props, "layers")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(1)
            .saturating_sub(1)
            .clamp(0, 7);
        states.insert("height", BedrockNbtVal::Int(layers));
        states.insert("covered_bit", BedrockNbtVal::Byte(0));
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash("minecraft:snow_layer", &states),
            is_waterlogged,
        };
    }

    // 9. Liquids (water / lava).
    if short == "water" || short == "lava" {
        let level = prop_val(props, "level")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(0)
            .clamp(0, 15);
        states.insert("liquid_depth", BedrockNbtVal::Int(level));
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash(java_name, &states),
            is_waterlogged: false,
        };
    }

    // 10. Light block (`minecraft:light` level 0..15 -> `minecraft:light_block_<level>`).
    if short == "light" {
        let level = prop_val(props, "level")
            .and_then(|s| s.parse::<u8>().ok())
            .unwrap_or(15)
            .min(15);
        let name = format!("minecraft:light_block_{level}");
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash(&name, &states),
            is_waterlogged,
        };
    }

    // 11. Rails (rail, powered_rail, detector_rail, activator_rail).
    if short.ends_with("rail") {
        let bedrock_name = map_java_block_name(java_name);
        let rail_dir = match prop_val(props, "shape").unwrap_or("north_south") {
            "north_south" => 0,
            "east_west" => 1,
            "ascending_east" => 2,
            "ascending_west" => 3,
            "ascending_north" => 4,
            "ascending_south" => 5,
            "south_east" => 6,
            "south_west" => 7,
            "north_west" => 8,
            "north_east" => 9,
            _ => 0,
        };
        states.insert("rail_direction", BedrockNbtVal::Int(rail_dir));
        if let Some(p) = prop_val(props, "powered") {
            states.insert("rail_data_bit", BedrockNbtVal::Byte(u8::from(p == "true")));
        }
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash(&bedrock_name, &states),
            is_waterlogged,
        };
    }

    // 12. Leaves (persistent + distance -> persistent_bit + update_bit).
    if short.ends_with("_leaves") {
        let bedrock_name = map_java_block_name(java_name);
        states.insert(
            "persistent_bit",
            BedrockNbtVal::Byte(u8::from(prop_val(props, "persistent") == Some("true"))),
        );
        states.insert("update_bit", BedrockNbtVal::Byte(0));
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash(&bedrock_name, &states),
            is_waterlogged,
        };
    }

    // 13. Beds (`*_bed` -> `minecraft:bed` with direction, head_piece_bit, occupied_bit).
    if short.ends_with("_bed") {
        let dir = match prop_val(props, "facing").unwrap_or("south") {
            "south" => 0,
            "west" => 1,
            "north" => 2,
            "east" => 3,
            _ => 0,
        };
        states.insert("direction", BedrockNbtVal::Int(dir));
        states.insert("head_piece_bit", BedrockNbtVal::Byte(u8::from(prop_val(props, "part") == Some("head"))));
        states.insert("occupied_bit", BedrockNbtVal::Byte(u8::from(prop_val(props, "occupied") == Some("true"))));
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash("minecraft:bed", &states),
            is_waterlogged,
        };
    }

    // 14. Furnaces / blast_furnace / smoker (`lit=true` uses `minecraft:lit_<name>`).
    if matches!(short, "furnace" | "blast_furnace" | "smoker") {
        let lit = prop_val(props, "lit") == Some("true");
        let bedrock_name = if lit {
            format!("minecraft:lit_{short}")
        } else {
            java_name.to_owned()
        };
        let facing = prop_val(props, "facing").unwrap_or("north");
        states.insert("minecraft:cardinal_direction", BedrockNbtVal::Str(facing.to_owned()));
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash(&bedrock_name, &states),
            is_waterlogged,
        };
    }

    // 15. Redstone ore / deepslate_redstone_ore (`lit=true` -> `lit_*`).
    if matches!(short, "redstone_ore" | "deepslate_redstone_ore") {
        let bedrock_name = if prop_val(props, "lit") == Some("true") {
            format!("minecraft:lit_{short}")
        } else {
            java_name.to_owned()
        };
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash(&bedrock_name, &states),
            is_waterlogged,
        };
    }

    // 16. Redstone lamp (`lit=true` -> `minecraft:lit_redstone_lamp`).
    if short == "redstone_lamp" {
        let bedrock_name = if prop_val(props, "lit") == Some("true") {
            "minecraft:lit_redstone_lamp"
        } else {
            "minecraft:redstone_lamp"
        };
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash(bedrock_name, &states),
            is_waterlogged,
        };
    }

    // 17. Torches & wall torches.
    if short.ends_with("torch") {
        let bedrock_name = map_java_block_name(java_name);
        let torch_dir = match prop_val(props, "facing") {
            Some("east") => "west",
            Some("west") => "east",
            Some("south") => "north",
            Some("north") => "south",
            _ => "top",
        };
        states.insert("torch_facing_direction", BedrockNbtVal::Str(torch_dir.to_owned()));
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash(&bedrock_name, &states),
            is_waterlogged,
        };
    }

    // 18. Buttons: facing_direction (0..5) + button_pressed_bit.
    if short.ends_with("_button") {
        let bedrock_name = map_java_block_name(java_name);
        let face_dir = match (
            prop_val(props, "face").unwrap_or("wall"),
            prop_val(props, "facing").unwrap_or("north"),
        ) {
            ("ceiling", _) => 0,
            ("floor", _) => 1,
            (_, "north") => 2,
            (_, "south") => 3,
            (_, "west") => 4,
            (_, "east") => 5,
            _ => 1,
        };
        states.insert("facing_direction", BedrockNbtVal::Int(face_dir));
        states.insert(
            "button_pressed_bit",
            BedrockNbtVal::Byte(u8::from(prop_val(props, "powered") == Some("true"))),
        );
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash(&bedrock_name, &states),
            is_waterlogged,
        };
    }

    // 19. Pressure plates.
    if short.ends_with("_pressure_plate") {
        let bedrock_name = map_java_block_name(java_name);
        let signal = if let Some(p) = prop_val(props, "power") {
            p.parse::<i32>().unwrap_or(0).clamp(0, 15)
        } else if prop_val(props, "powered") == Some("true") {
            15
        } else {
            0
        };
        states.insert("redstone_signal", BedrockNbtVal::Int(signal));
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash(&bedrock_name, &states),
            is_waterlogged,
        };
    }

    // 20. Redstone wire.
    if short == "redstone_wire" {
        let signal = prop_val(props, "power")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(0)
            .clamp(0, 15);
        states.insert("redstone_signal", BedrockNbtVal::Int(signal));
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash("minecraft:redstone_wire", &states),
            is_waterlogged,
        };
    }

    // 21. Repeater & comparator.
    if short == "repeater" {
        let name = if prop_val(props, "powered") == Some("true") {
            "minecraft:powered_repeater"
        } else {
            "minecraft:unpowered_repeater"
        };
        let facing = prop_val(props, "facing").unwrap_or("north");
        let delay = prop_val(props, "delay")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(1)
            .saturating_sub(1)
            .clamp(0, 3);
        states.insert("minecraft:cardinal_direction", BedrockNbtVal::Str(facing.to_owned()));
        states.insert("repeater_delay", BedrockNbtVal::Int(delay));
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash(name, &states),
            is_waterlogged,
        };
    }
    if short == "comparator" {
        let name = if prop_val(props, "powered") == Some("true") {
            "minecraft:powered_comparator"
        } else {
            "minecraft:unpowered_comparator"
        };
        let facing = prop_val(props, "facing").unwrap_or("north");
        states.insert("minecraft:cardinal_direction", BedrockNbtVal::Str(facing.to_owned()));
        states.insert("output_lit_bit", BedrockNbtVal::Byte(u8::from(prop_val(props, "powered") == Some("true"))));
        states.insert("output_subtract_bit", BedrockNbtVal::Byte(u8::from(prop_val(props, "mode") == Some("subtract"))));
        return BlockStateMapping {
            bedrock_runtime_id: bedrock_block_state_hash(name, &states),
            is_waterlogged,
        };
    }

    // 22. Generic directional / stateful blocks (chests, barrels, hoppers, pistons, crops, farmland, etc.).
    let bedrock_name = map_java_block_name(java_name);
    if short == "bedrock" {
        states.insert("infiniburn_bit", BedrockNbtVal::Byte(0));
    } else if short == "tnt" {
        states.insert(
            "explode_bit",
            BedrockNbtVal::Byte(u8::from(prop_val(props, "unstable") == Some("true"))),
        );
    } else if matches!(short, "sugar_cane" | "cactus") {
        let age = prop_val(props, "age")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(0)
            .clamp(0, 15);
        states.insert("age", BedrockNbtVal::Int(age));
    } else if short == "observer" {
        let facing = prop_val(props, "facing").unwrap_or("north");
        states.insert("minecraft:facing_direction", BedrockNbtVal::Str(facing.to_owned()));
        states.insert(
            "powered_bit",
            BedrockNbtVal::Byte(u8::from(prop_val(props, "powered") == Some("true"))),
        );
    } else if short == "lectern" {
        let facing = prop_val(props, "facing").unwrap_or("south");
        states.insert("minecraft:cardinal_direction", BedrockNbtVal::Str(facing.to_owned()));
        states.insert(
            "powered_bit",
            BedrockNbtVal::Byte(u8::from(prop_val(props, "powered") == Some("true"))),
        );
    } else if short == "loom" {
        let dir = match prop_val(props, "facing").unwrap_or("south") {
            "south" => 0,
            "west" => 1,
            "north" => 2,
            "east" => 3,
            _ => 0,
        };
        states.insert("direction", BedrockNbtVal::Int(dir));
    } else if matches!(short, "bee_nest" | "beehive") {
        let dir = match prop_val(props, "facing").unwrap_or("south") {
            "south" => 0,
            "west" => 1,
            "north" => 2,
            "east" => 3,
            _ => 0,
        };
        let hl = prop_val(props, "honey_level")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(0)
            .clamp(0, 5);
        states.insert("direction", BedrockNbtVal::Int(dir));
        states.insert("honey_level", BedrockNbtVal::Int(hl));
    } else if short == "composter" {
        let lvl = prop_val(props, "level")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(0)
            .clamp(0, 8);
        states.insert("composter_fill_level", BedrockNbtVal::Int(lvl));
    } else if short == "cauldron" {
        states.insert("cauldron_liquid", BedrockNbtVal::Str("water".to_owned()));
        states.insert("fill_level", BedrockNbtVal::Int(0));
    } else if short == "brewing_stand" {
        states.insert(
            "brewing_stand_slot_a_bit",
            BedrockNbtVal::Byte(u8::from(prop_val(props, "has_bottle_0") == Some("true"))),
        );
        states.insert(
            "brewing_stand_slot_b_bit",
            BedrockNbtVal::Byte(u8::from(prop_val(props, "has_bottle_1") == Some("true"))),
        );
        states.insert(
            "brewing_stand_slot_c_bit",
            BedrockNbtVal::Byte(u8::from(prop_val(props, "has_bottle_2") == Some("true"))),
        );
    } else if short == "grindstone" {
        let att = match prop_val(props, "face").unwrap_or("floor") {
            "ceiling" => "hanging",
            "wall" => "side",
            _ => "standing",
        };
        let dir = match prop_val(props, "facing").unwrap_or("south") {
            "south" => 0,
            "west" => 1,
            "north" => 2,
            "east" => 3,
            _ => 0,
        };
        states.insert("attachment", BedrockNbtVal::Str(att.to_owned()));
        states.insert("direction", BedrockNbtVal::Int(dir));
    } else if short == "bell" {
        let att = match prop_val(props, "attachment").unwrap_or("floor") {
            "ceiling" => "hanging",
            "single_wall" => "side",
            "double_wall" => "multiple",
            _ => "standing",
        };
        let dir = match prop_val(props, "facing").unwrap_or("south") {
            "south" => 0,
            "west" => 1,
            "north" => 2,
            "east" => 3,
            _ => 0,
        };
        states.insert("attachment", BedrockNbtVal::Str(att.to_owned()));
        states.insert("direction", BedrockNbtVal::Int(dir));
        states.insert(
            "toggle_bit",
            BedrockNbtVal::Byte(u8::from(prop_val(props, "powered") == Some("true"))),
        );
    } else if short == "lever" {
        let ldir = match (
            prop_val(props, "face").unwrap_or("floor"),
            prop_val(props, "facing").unwrap_or("north"),
        ) {
            ("ceiling", "east" | "west") => "down_east_west",
            ("ceiling", _) => "down_north_south",
            ("floor", "east" | "west") => "up_east_west",
            ("floor", _) => "up_north_south",
            (_, "east") => "east",
            (_, "west") => "west",
            (_, "south") => "south",
            _ => "north",
        };
        states.insert("lever_direction", BedrockNbtVal::Str(ldir.to_owned()));
        states.insert(
            "open_bit",
            BedrockNbtVal::Byte(u8::from(prop_val(props, "powered") == Some("true"))),
        );
    } else if short == "pointed_dripstone" || short == "icicle" {
        let thick = match prop_val(props, "thickness").unwrap_or("tip") {
            "tip_merge" => "merge",
            other => other,
        };
        let hanging = u8::from(prop_val(props, "vertical_direction") == Some("down"));
        states.insert("dripstone_thickness", BedrockNbtVal::Str(thick.to_owned()));
        states.insert("hanging", BedrockNbtVal::Byte(hanging));
    } else if matches!(short, "frosted_ice" | "brittle_ice") {
        let age = prop_val(props, "age")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(0)
            .clamp(0, 3);
        states.insert("age", BedrockNbtVal::Int(age));
    } else if short == "bamboo" {
        let age_bit = u8::from(prop_val(props, "stage") == Some("1"));
        let leaf = match prop_val(props, "leaves").unwrap_or("none") {
            "small" => "small_leaves",
            "large" => "large_leaves",
            _ => "no_leaves",
        };
        let thick = if prop_val(props, "age") == Some("1") {
            "thick"
        } else {
            "thin"
        };
        states.insert("age_bit", BedrockNbtVal::Byte(age_bit));
        states.insert("bamboo_leaf_size", BedrockNbtVal::Str(leaf.to_owned()));
        states.insert("bamboo_stalk_thickness", BedrockNbtVal::Str(thick.to_owned()));
    } else if short == "vine" {
        let mut bits = 0i32;
        if prop_val(props, "south") == Some("true") {
            bits |= 1;
        }
        if prop_val(props, "west") == Some("true") {
            bits |= 2;
        }
        if prop_val(props, "north") == Some("true") {
            bits |= 4;
        }
        if prop_val(props, "east") == Some("true") {
            bits |= 8;
        }
        states.insert("vine_direction_bits", BedrockNbtVal::Int(bits));
    } else if matches!(short, "leaf_litter" | "pink_petals" | "wildflowers") {
        let amount = prop_val(props, "segment_amount")
            .or_else(|| prop_val(props, "flower_amount"))
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(1)
            .clamp(1, 4);
        let facing = match prop_val(props, "facing") {
            Some(f @ ("north" | "south" | "east" | "west")) => f,
            _ => "south",
        };
        states.insert("growth", BedrockNbtVal::Int(amount - 1));
        states.insert(
            "minecraft:cardinal_direction",
            BedrockNbtVal::Str(facing.to_owned()),
        );
    } else if short.ends_with("_sapling") {
        let age_bit = u8::from(prop_val(props, "stage") == Some("1"));
        states.insert("age_bit", BedrockNbtVal::Byte(age_bit));
    } else if short == "scaffolding" {
        let stab = prop_val(props, "distance")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(0)
            .clamp(0, 7);
        let check = u8::from(prop_val(props, "bottom") == Some("true"));
        states.insert("stability", BedrockNbtVal::Int(stab));
        states.insert("stability_check", BedrockNbtVal::Byte(check));
    } else if short.ends_with("copper_bulb") {
        states.insert(
            "lit",
            BedrockNbtVal::Byte(u8::from(prop_val(props, "lit") == Some("true"))),
        );
        states.insert(
            "powered_bit",
            BedrockNbtVal::Byte(u8::from(prop_val(props, "powered") == Some("true"))),
        );
    } else if short == "vault" {
        let facing = prop_val(props, "facing").unwrap_or("south");
        let vstate = prop_val(props, "vault_state").unwrap_or("inactive");
        states.insert(
            "minecraft:cardinal_direction",
            BedrockNbtVal::Str(facing.to_owned()),
        );
        states.insert(
            "ominous",
            BedrockNbtVal::Byte(u8::from(prop_val(props, "ominous") == Some("true"))),
        );
        states.insert("vault_state", BedrockNbtVal::Str(vstate.to_owned()));
    } else if short == "chiseled_bookshelf" {
        let dir = match prop_val(props, "facing").unwrap_or("south") {
            "south" => 0,
            "west" => 1,
            "north" => 2,
            "east" => 3,
            _ => 0,
        };
        let mut mask = 0i32;
        for (bit, key) in [
            (0, "slot_0_occupied"),
            (1, "slot_1_occupied"),
            (2, "slot_2_occupied"),
            (3, "slot_3_occupied"),
            (4, "slot_4_occupied"),
            (5, "slot_5_occupied"),
        ] {
            if prop_val(props, key) == Some("true") {
                mask |= 1 << bit;
            }
        }
        states.insert("books_stored", BedrockNbtVal::Int(mask));
        states.insert("direction", BedrockNbtVal::Int(dir));
    } else if short == "decorated_pot" {
        let dir = match prop_val(props, "facing").unwrap_or("south") {
            "south" => 0,
            "west" => 1,
            "north" => 2,
            "east" => 3,
            _ => 0,
        };
        states.insert("direction", BedrockNbtVal::Int(dir));
    } else if short == "end_portal_frame" {
        let facing = prop_val(props, "facing").unwrap_or("south");
        states.insert(
            "end_portal_eye_bit",
            BedrockNbtVal::Byte(u8::from(prop_val(props, "eye") == Some("true"))),
        );
        states.insert(
            "minecraft:cardinal_direction",
            BedrockNbtVal::Str(facing.to_owned()),
        );
    } else if short == "respawn_anchor" {
        let charge = prop_val(props, "charges")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(0)
            .clamp(0, 4);
        states.insert("respawn_anchor_charge", BedrockNbtVal::Int(charge));
    } else if matches!(
        short,
        "amethyst_cluster"
            | "ice_crystal"
            | "small_amethyst_bud"
            | "medium_amethyst_bud"
            | "large_amethyst_bud"
    ) {
        let face = prop_val(props, "facing").unwrap_or("up");
        states.insert("minecraft:block_face", BedrockNbtVal::Str(face.to_owned()));
    } else if matches!(short, "sculk_sensor" | "calibrated_sculk_sensor") {
        let phase = match prop_val(props, "sculk_sensor_phase").unwrap_or("inactive") {
            "active" => 1,
            "cooldown" => 2,
            _ => 0,
        };
        states.insert("sculk_sensor_phase", BedrockNbtVal::Int(phase));
        if short == "calibrated_sculk_sensor" {
            let facing = prop_val(props, "facing").unwrap_or("north");
            states.insert(
                "minecraft:cardinal_direction",
                BedrockNbtVal::Str(facing.to_owned()),
            );
        }
    } else if short == "sculk_catalyst" {
        states.insert(
            "bloom",
            BedrockNbtVal::Byte(u8::from(prop_val(props, "bloom") == Some("true"))),
        );
    } else if short == "sculk_shrieker" {
        states.insert(
            "active",
            BedrockNbtVal::Byte(u8::from(prop_val(props, "shrieking") == Some("true"))),
        );
        states.insert(
            "can_summon",
            BedrockNbtVal::Byte(u8::from(prop_val(props, "can_summon") == Some("true"))),
        );
    } else if short == "purpur_block" {
        states.insert("pillar_axis", BedrockNbtVal::Str("y".to_owned()));
    } else if short.ends_with("_wall_sign")
        || short.ends_with("_glazed_terracotta")
        || short == "end_rod"
        || short.ends_with("lightning_rod")
    {
        let dir = match prop_val(props, "facing").unwrap_or("north") {
            "down" => 0,
            "up" => 1,
            "north" => 2,
            "south" => 3,
            "west" => 4,
            "east" => 5,
            _ => 2,
        };
        states.insert("facing_direction", BedrockNbtVal::Int(dir));
        if short.ends_with("lightning_rod") {
            states.insert(
                "powered_bit",
                BedrockNbtVal::Byte(u8::from(prop_val(props, "powered") == Some("true"))),
            );
        }
    } else if matches!(
        short,
        "chest"
            | "trapped_chest"
            | "ender_chest"
            | "anvil"
            | "chipped_anvil"
            | "damaged_anvil"
            | "stonecutter"
            | "campfire"
            | "soul_campfire"
            | "carved_pumpkin"
            | "jack_o_lantern"
    ) {
        if let Some(f) = prop_val(props, "facing") {
            states.insert("minecraft:cardinal_direction", BedrockNbtVal::Str(f.to_owned()));
        }
        if let Some(lit) = prop_val(props, "lit")
            && matches!(short, "campfire" | "soul_campfire")
        {
            states.insert("extinguished", BedrockNbtVal::Byte(u8::from(lit == "false")));
        }
        if let Some(hl) = prop_val(props, "honey_level")
            && let Ok(v) = hl.parse::<i32>()
        {
            states.insert("honey_level", BedrockNbtVal::Int(v.clamp(0, 5)));
        }
    } else if matches!(short, "barrel" | "dispenser" | "dropper" | "hopper" | "piston" | "sticky_piston" | "observer" | "ladder") {
        if let Some(f) = prop_val(props, "facing") {
            let dir = match f {
                "down" => 0,
                "up" => 1,
                "north" => 2,
                "south" => 3,
                "west" => 4,
                "east" => 5,
                _ => 2,
            };
            states.insert("facing_direction", BedrockNbtVal::Int(dir));
        }
        if short == "barrel" {
            states.insert("open_bit", BedrockNbtVal::Byte(u8::from(prop_val(props, "open") == Some("true"))));
        }
        if short == "hopper" {
            states.insert("toggle_bit", BedrockNbtVal::Byte(u8::from(prop_val(props, "enabled") == Some("false"))));
        }
        if matches!(short, "dispenser" | "dropper") {
            states.insert("triggered_bit", BedrockNbtVal::Byte(u8::from(prop_val(props, "triggered") == Some("true"))));
        }
        if short == "observer" {
            states.insert("powered_bit", BedrockNbtVal::Byte(u8::from(prop_val(props, "powered") == Some("true"))));
        }
    } else if short == "farmland" {
        let m = prop_val(props, "moisture")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(0)
            .clamp(0, 7);
        states.insert("moisturized_amount", BedrockNbtVal::Int(m));
    } else if matches!(short, "wheat" | "carrots" | "potatoes" | "beetroots" | "nether_wart" | "sweet_berry_bush" | "torchflower_crop") {
        let age = prop_val(props, "age")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(0);
        let key = if short == "nether_wart" { "age" } else { "growth" };
        states.insert(key, BedrockNbtVal::Int(age));
    } else if short == "lantern" || short == "soul_lantern" {
        states.insert("hanging", BedrockNbtVal::Byte(u8::from(prop_val(props, "hanging") == Some("true"))));
    } else if short == "cake" {
        let bites = prop_val(props, "bites")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(0)
            .clamp(0, 6);
        states.insert("bite_counter", BedrockNbtVal::Int(bites));
    } else if short.ends_with("candle") {
        let candles = prop_val(props, "candles")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(1)
            .saturating_sub(1)
            .clamp(0, 3);
        states.insert("candles", BedrockNbtVal::Int(candles));
        states.insert("lit", BedrockNbtVal::Byte(u8::from(prop_val(props, "lit") == Some("true"))));
    } else if let Some(rot) = prop_val(props, "rotation")
        && let Ok(r) = rot.parse::<i32>()
    {
        states.insert("ground_sign_direction", BedrockNbtVal::Int(r.clamp(0, 15)));
    } else if prop_val(props, "half").is_some()
        && matches!(
            short,
            "sunflower" | "lilac" | "rose_bush" | "peony" | "tall_grass" | "large_fern" | "pitcher_plant"
        )
    {
        states.insert(
            "upper_block_bit",
            BedrockNbtVal::Byte(u8::from(prop_val(props, "half") == Some("upper"))),
        );
    } else if matches!(short, "water_cauldron" | "lava_cauldron" | "powder_snow_cauldron") {
        let fill = if short == "lava_cauldron" {
            6
        } else {
            prop_val(props, "level")
                .and_then(|s| s.parse::<i32>().ok())
                .unwrap_or(1)
                .saturating_mul(2)
                .clamp(0, 6)
        };
        let liq = match short {
            "lava_cauldron" => "lava",
            "powder_snow_cauldron" => "powder_snow",
            _ => "water",
        };
        states.insert("fill_level", BedrockNbtVal::Int(fill));
        states.insert("cauldron_liquid", BedrockNbtVal::Str(liq.to_owned()));
    } else if short == "grass_block" || short == "podzol" || short == "mycelium" {
        // Bedrock grass_block/podzol/mycelium have no `snowy` state in FNV-1a hash (client renders snow from block above).
    }

    BlockStateMapping {
        bedrock_runtime_id: bedrock_block_state_hash(&bedrock_name, &states),
        is_waterlogged,
    }
}

fn map_slab_block_name(short: &str, is_double: bool) -> String {
    let base_override = match short {
        "stone_slab" => Some("normal_stone"),
        "snow_brick_slab" => Some("quartz"),
        "packed_ice_brick_slab" => Some("prismarine_brick"),
        "calcite_slab" => Some("diorite"),
        "polished_calcite_slab" | "polished_calcite_brick_slab" => Some("polished_diorite"),
        _ => None,
    };
    let base = base_override.unwrap_or_else(|| short.strip_suffix("_slab").unwrap_or(short));
    if is_double {
        format!("minecraft:{base}_double_slab")
    } else {
        format!("minecraft:{base}_slab")
    }
}

/// Normalize Java 26.3 block registry names to Bedrock 1.26.66 block identifiers.
pub fn map_java_block_name(java: &str) -> String {
    let short = java.strip_prefix("minecraft:").unwrap_or(java);
    if short.ends_with("_bed") {
        return "minecraft:bed".to_owned();
    }
    if short.ends_with("_wall_banner") {
        return "minecraft:wall_banner".to_owned();
    }
    if short.ends_with("_banner") {
        return "minecraft:standing_banner".to_owned();
    }
    if short.starts_with("potted_") {
        return "minecraft:flower_pot".to_owned();
    }
    if let Some(wood) = short.strip_suffix("_wall_hanging_sign") {
        return format!("minecraft:{wood}_hanging_sign");
    }
    if let Some(stem) = short.strip_suffix("_wall_head") {
        return format!("minecraft:{stem}_head");
    }
    if let Some(stem) = short.strip_suffix("_wall_skull") {
        return format!("minecraft:{stem}_skull");
    }
    let mapped = match short {
        "cave_air" | "void_air" => "minecraft:air",
        "snow_block" => "minecraft:snow",
        "snow" => "minecraft:snow_layer",
        "terracotta" => "minecraft:hardened_clay",
        "nether_bricks" => "minecraft:nether_brick",
        "bricks" => "minecraft:brick_block",
        "cobweb" => "minecraft:web",
        "note_block" => "minecraft:noteblock",
        "spawner" => "minecraft:mob_spawner",
        "end_stone_bricks" => "minecraft:end_bricks",
        "end_stone_brick_stairs" => "minecraft:end_brick_stairs",
        "cobblestone_stairs" => "minecraft:stone_stairs",
        "stone_stairs" => "minecraft:normal_stone_stairs",
        "prismarine_brick_stairs" => "minecraft:prismarine_bricks_stairs",
        "magma_block" => "minecraft:magma",
        "red_nether_bricks" => "minecraft:red_nether_brick",
        "slime_block" => "minecraft:slime",
        "jack_o_lantern" => "minecraft:lit_pumpkin",
        "melon" => "minecraft:melon_block",
        "lily_pad" => "minecraft:waterlily",
        "sugar_cane" => "minecraft:reeds",
        "dead_bush" => "minecraft:deadbush",
        "dirt_path" => "minecraft:grass_path",
        "flowering_azalea_leaves" => "minecraft:azalea_leaves_flowered",
        "frogspawn" => "minecraft:frog_spawn",
        "light_gray_glazed_terracotta" => "minecraft:silver_glazed_terracotta",
        "nether_quartz_ore" => "minecraft:quartz_ore",
        "oak_button" => "minecraft:wooden_button",
        "oak_door" => "minecraft:wooden_door",
        "oak_fence_gate" => "minecraft:fence_gate",
        "oak_pressure_plate" => "minecraft:wooden_pressure_plate",
        "oak_trapdoor" => "minecraft:trapdoor",
        "oak_sign" => "minecraft:standing_sign",
        "spruce_sign" => "minecraft:spruce_standing_sign",
        "birch_sign" => "minecraft:birch_standing_sign",
        "jungle_sign" => "minecraft:jungle_standing_sign",
        "acacia_sign" => "minecraft:acacia_standing_sign",
        "dark_oak_sign" => "minecraft:darkoak_standing_sign",
        "mangrove_sign" => "minecraft:mangrove_standing_sign",
        "cherry_sign" => "minecraft:cherry_standing_sign",
        "bamboo_sign" => "minecraft:bamboo_standing_sign",
        "crimson_sign" => "minecraft:crimson_standing_sign",
        "warped_sign" => "minecraft:warped_standing_sign",
        "pale_oak_sign" => "minecraft:pale_oak_standing_sign",
        "oak_wall_sign" => "minecraft:wall_sign",
        "dark_oak_wall_sign" => "minecraft:darkoak_wall_sign",
        "stonecutter" => "minecraft:stonecutter_block",
        "shulker_box" => "minecraft:undyed_shulker_box",
        "powered_rail" => "minecraft:golden_rail",
        "rooted_dirt" => "minecraft:dirt_with_roots",
        "small_dripleaf" => "minecraft:small_dripleaf_block",
        "big_dripleaf_stem" => "minecraft:big_dripleaf",
        "stone_slab" => "minecraft:normal_stone_slab",
        "waxed_copper_block" => "minecraft:waxed_copper",
        "beetroots" => "minecraft:beetroot",
        "attached_melon_stem" => "minecraft:melon_stem",
        "attached_pumpkin_stem" => "minecraft:pumpkin_stem",
        "cave_vines_plant" => "minecraft:cave_vines",
        "kelp_plant" => "minecraft:kelp",
        "twisting_vines_plant" => "minecraft:twisting_vines",
        "weeping_vines_plant" => "minecraft:weeping_vines",
        "tall_seagrass" => "minecraft:seagrass",
        "water_cauldron" | "lava_cauldron" | "powder_snow_cauldron" => "minecraft:cauldron",
        "wall_torch" => "minecraft:torch",
        "redstone_wall_torch" => "minecraft:redstone_torch",
        "soul_wall_torch" => "minecraft:soul_torch",
        "copper_wall_torch" => "minecraft:copper_torch",
        "nether_portal" => "minecraft:portal",
        "tripwire" => "minecraft:trip_wire",
        "piston_head" => "minecraft:piston_arm_collision",
        "moving_piston" => "minecraft:moving_block",
        "light" => "minecraft:light_block_15",
        "test_block" | "test_instance_block" => "minecraft:structure_block",
        // Java 26.4 blocks absent from BDS 1.26.66 vanilla palette -> shape-preserving equivalents.
        "snow_bricks" => "minecraft:snow",
        "snow_brick_slab" => "minecraft:quartz_slab",
        "snow_brick_stairs" => "minecraft:quartz_stairs",
        "snow_brick_wall" => "minecraft:diorite_wall",
        "packed_ice_bricks" | "chiseled_packed_ice" => "minecraft:packed_ice",
        "packed_ice_brick_slab" => "minecraft:prismarine_brick_slab",
        "packed_ice_brick_stairs" => "minecraft:prismarine_bricks_stairs",
        "packed_ice_brick_wall" => "minecraft:prismarine_wall",
        "brittle_ice" => "minecraft:frosted_ice",
        "ice_crystal" => "minecraft:amethyst_cluster",
        "icicle" => "minecraft:pointed_dripstone",
        "calcite_pillar" => "minecraft:quartz_pillar",
        "calcite_slab" => "minecraft:diorite_slab",
        "calcite_stairs" => "minecraft:diorite_stairs",
        "calcite_wall" | "polished_calcite_wall" | "polished_calcite_brick_wall" => {
            "minecraft:diorite_wall"
        }
        "polished_calcite" | "polished_calcite_bricks" => "minecraft:calcite",
        "polished_calcite_slab" | "polished_calcite_brick_slab" => {
            "minecraft:polished_diorite_slab"
        }
        "polished_calcite_stairs" | "polished_calcite_brick_stairs" => {
            "minecraft:polished_diorite_stairs"
        }
        "chiseled_soulshale" => "minecraft:soul_soil",
        _ => return java.to_owned(),
    };
    mapped.to_owned()
}

// ============================================================================
// Item Mapping (Java 26.3 -> BDS 1.26.66 ItemRegistry)
// ============================================================================

#[derive(Deserialize)]
struct JavaItemsFile {
    items: Vec<JavaItemDef>,
}

#[derive(Deserialize)]
struct JavaItemDef {
    id: usize,
    name: String,
}

fn map_java_item_name_to_bedrock(java: &str) -> String {
    let short = java.strip_prefix("minecraft:").unwrap_or(java);
    if short == "straw_bed" {
        return "minecraft:straw_bed".to_owned();
    }
    if short.ends_with("_bed") {
        return "minecraft:bed".to_owned();
    }
    if short.ends_with("_banner") {
        return "minecraft:banner".to_owned();
    }
    if short.ends_with("_sign") && !short.ends_with("_hanging_sign") {
        // Bedrock uses `<wood>_sign` for inventory items (`*_standing_sign` is the placed block).
        return java.to_owned();
    }
    if short == "map" {
        return "minecraft:empty_map".to_owned();
    }
    if short.ends_with("_map") && short != "filled_map" && short != "empty_map" {
        return "minecraft:filled_map".to_owned();
    }
    match short {
        "nether_brick" => "minecraft:netherbrick".to_owned(),
        "stone_stairs" => "minecraft:normal_stone_stairs".to_owned(),
        "item_frame" => "minecraft:frame".to_owned(),
        "glow_item_frame" => "minecraft:glow_frame".to_owned(),
        "light" => "minecraft:light_block_15".to_owned(),
        "zombified_piglin_spawn_egg" => "minecraft:zombie_pigman_spawn_egg".to_owned(),
        "tipped_arrow" | "spectral_arrow" => "minecraft:arrow".to_owned(),
        "furnace_minecart" => "minecraft:minecart".to_owned(),
        "debug_stick" => "minecraft:stick".to_owned(),
        "knowledge_book" => "minecraft:book".to_owned(),
        "ice_ball" => "minecraft:snowball".to_owned(),
        _ => map_java_block_name(java),
    }
}

/// Decode canonical BDS `block_runtime_id` values from a raw protocol-`2225`
/// `CreativeContent` packet body (`network_id -> block_runtime_id`, preferring `metadata == 0`).
fn parse_creative_block_runtime_ids(creative_blob: &[u8]) -> HashMap<i16, i32> {
    let mut pos = 0usize;
    let Ok(group_count) = read_var_u32(creative_blob, &mut pos) else {
        return HashMap::new();
    };
    for _ in 0..group_count {
        if pos >= creative_blob.len() {
            return HashMap::new();
        }
        pos += 1; // category
        if read_var_str(creative_blob, &mut pos).is_err() {
            return HashMap::new();
        }
        // Icon ItemStack (always reads all 5 fields in 2225)
        if read_var_i32(creative_blob, &mut pos).is_err() {
            return HashMap::new();
        }
        if pos + 2 > creative_blob.len() {
            return HashMap::new();
        }
        pos += 2; // count
        if read_var_u32(creative_blob, &mut pos).is_err()
            || read_var_i32(creative_blob, &mut pos).is_err()
        {
            return HashMap::new();
        }
        let Ok(extra_len) = read_var_u32(creative_blob, &mut pos) else {
            return HashMap::new();
        };
        let Some(next) = pos.checked_add(extra_len as usize) else {
            return HashMap::new();
        };
        if next > creative_blob.len() {
            return HashMap::new();
        }
        pos = next;
    }

    let Ok(item_count) = read_var_u32(creative_blob, &mut pos) else {
        return HashMap::new();
    };
    let mut best: HashMap<i16, (u32, i32)> = HashMap::with_capacity(item_count as usize);
    for _ in 0..item_count {
        if read_var_u32(creative_blob, &mut pos).is_err() {
            break; // creative_item_network_id
        }
        let Ok(network_id_i32) = read_var_i32(creative_blob, &mut pos) else {
            break;
        };
        let network_id = network_id_i32 as i16;
        if pos + 2 > creative_blob.len() {
            break;
        }
        pos += 2; // count
        let Ok(metadata) = read_var_u32(creative_blob, &mut pos) else {
            break;
        };
        let Ok(block_runtime_id) = read_var_i32(creative_blob, &mut pos) else {
            break;
        };
        let Ok(extra_len) = read_var_u32(creative_blob, &mut pos) else {
            break;
        };
        let Some(next) = pos.checked_add(extra_len as usize) else {
            break;
        };
        if next > creative_blob.len() {
            break;
        }
        pos = next;
        if read_var_u32(creative_blob, &mut pos).is_err() {
            break; // group_index
        }
        match best.get_mut(&network_id) {
            None => {
                best.insert(network_id, (metadata, block_runtime_id));
            }
            Some((prev_meta, prev_brid)) if *prev_meta != 0 && metadata == 0 => {
                *prev_meta = 0;
                *prev_brid = block_runtime_id;
            }
            _ => {}
        }
    }
    best.into_iter()
        .map(|(nid, (_, brid))| (nid, brid))
        .collect()
}

fn build_item_table(
    data_dir: &Path,
    captured_registry: &[BdsItemRegistryEntry],
    default_block_hashes: &HashMap<String, u32>,
    creative_content_blob: &[u8],
) -> Res<(Vec<JavaItemMapping>, Vec<BdsItemRegistryEntry>, usize)> {
    let text = fs::read_to_string(data_dir.join("items.json"))
        .map_err(|e| format!("reading items.json: {e}"))?;
    let parsed: JavaItemsFile =
        serde_json::from_str(&text).map_err(|e| format!("parsing items.json: {e}"))?;

    let max_id = parsed.items.iter().map(|i| i.id).max().unwrap_or(0);
    let total = max_id + 1;

    // Build lookup by Bedrock item name from captured BDS ItemRegistry.
    let mut bds_by_name: HashMap<&str, &BdsItemRegistryEntry> =
        HashMap::with_capacity(captured_registry.len());
    for entry in captured_registry {
        bds_by_name.insert(entry.name.as_str(), entry);
    }

    // Extract canonical BDS block_runtime_ids from CreativeContent so block-items match
    // retail Bedrock's exact item-form blockstate (including item-form blocks where brid == 0).
    let creative_brid = parse_creative_block_runtime_ids(creative_content_blob);

    let mut fallback_registry: Vec<BdsItemRegistryEntry> = Vec::new();
    let mut fallback_by_name: HashMap<String, i16> = HashMap::new();
    let use_captured = !captured_registry.is_empty();
    let mut java_items = vec![
        JavaItemMapping {
            network_id: 0,
            block_runtime_id: 0,
            component_based: false,
            name: "minecraft:air".to_owned(),
        };
        total
    ];
    let mut matched = 0usize;

    for item in &parsed.items {
        if item.id == 0 {
            matched += 1;
            java_items[0] = JavaItemMapping {
                network_id: 0,
                block_runtime_id: 0,
                component_based: false,
                name: "minecraft:air".to_owned(),
            };
            continue;
        }
        let bedrock_name = map_java_item_name_to_bedrock(&item.name);
        let fallback_block_runtime_id = default_block_hashes
            .get(&item.name)
            .copied()
            .unwrap_or(0) as i32;

        if use_captured {
            if let Some(bds_entry) = bds_by_name
                .get(bedrock_name.as_str())
                .or_else(|| bds_by_name.get(item.name.as_str()))
            {
                matched += 1;
                let block_runtime_id = creative_brid
                    .get(&bds_entry.runtime_id)
                    .copied()
                    .unwrap_or(fallback_block_runtime_id);
                java_items[item.id] = JavaItemMapping {
                    network_id: bds_entry.runtime_id,
                    block_runtime_id,
                    component_based: bds_entry.component_based,
                    name: bds_entry.name.clone(),
                };
            } else {
                // Fallback to stone/air-safe entry if an experimental item is absent from BDS.
                let fallback_id = bds_by_name
                    .get("minecraft:stone")
                    .map_or(1i16, |e| e.runtime_id);
                let block_runtime_id = creative_brid
                    .get(&fallback_id)
                    .copied()
                    .unwrap_or(fallback_block_runtime_id);
                java_items[item.id] = JavaItemMapping {
                    network_id: fallback_id,
                    block_runtime_id,
                    component_based: false,
                    name: bedrock_name,
                };
            }
        } else {
            // Deduplicate fallback ItemRegistry entries by Bedrock item name so Java items
            // sharing a Bedrock identifier (e.g. colored *_bed -> minecraft:bed, *_banner ->
            // minecraft:banner, 26.4 fallback blocks) reuse one canonical runtime_id instead of
            // emitting conflicting duplicate names that break reverse lookup and recipe projection.
            let rid = match fallback_by_name.get(&bedrock_name) {
                Some(&existing) => existing,
                None => {
                    let assigned = item.id as i16;
                    fallback_by_name.insert(bedrock_name.clone(), assigned);
                    fallback_registry.push(BdsItemRegistryEntry {
                        name: bedrock_name.clone(),
                        runtime_id: assigned,
                        component_based: false,
                        version: 2,
                    });
                    assigned
                }
            };
            matched += 1;
            java_items[item.id] = JavaItemMapping {
                network_id: rid,
                block_runtime_id: fallback_block_runtime_id,
                component_based: false,
                name: bedrock_name,
            };
        }
    }

    let final_registry = if use_captured {
        captured_registry.to_vec()
    } else {
        fallback_registry
    };

    Ok((java_items, final_registry, matched))
}

// ============================================================================
// Entity Mapping (Java 26.3 -> BDS 1.26.66 Actor Identifiers)
// ============================================================================

#[derive(Deserialize)]
struct JavaEntitiesFile {
    entities: Vec<JavaEntityDef>,
}

#[derive(Deserialize)]
struct JavaEntityDef {
    id: usize,
    name: String,
}

fn build_entity_table(data_dir: &Path) -> Res<Vec<String>> {
    let text = fs::read_to_string(data_dir.join("entities.json"))
        .map_err(|e| format!("reading entities.json: {e}"))?;
    let parsed: JavaEntitiesFile =
        serde_json::from_str(&text).map_err(|e| format!("parsing entities.json: {e}"))?;

    let max_id = parsed.entities.iter().map(|e| e.id).max().unwrap_or(0);
    let mut table = vec!["minecraft:armor_stand".to_owned(); max_id + 1];
    for ent in &parsed.entities {
        table[ent.id] = map_java_entity_name(&ent.name);
    }
    Ok(table)
}

pub fn map_java_entity_name(java: &str) -> String {
    let short = java.strip_prefix("minecraft:").unwrap_or(java);
    if short.ends_with("_chest_boat") || short == "bamboo_chest_raft" {
        return "minecraft:chest_boat".to_owned();
    }
    if short.ends_with("_boat") || short == "bamboo_raft" {
        return "minecraft:boat".to_owned();
    }
    let mapped = match short {
        "breeze_wind_charge" => "minecraft:breeze_wind_charge_projectile",
        "wind_charge" => "minecraft:wind_charge_projectile",
        "end_crystal" => "minecraft:ender_crystal",
        "evoker" | "illusioner" => "minecraft:evocation_illager",
        "evoker_fangs" => "minecraft:evocation_fang",
        "experience_bottle" => "minecraft:xp_bottle",
        "experience_orb" => "minecraft:xp_orb",
        "eye_of_ender" => "minecraft:eye_of_ender_signal",
        "firework_rocket" => "minecraft:fireworks_rocket",
        "fishing_bobber" => "minecraft:fishing_hook",
        "trident" => "minecraft:thrown_trident",
        "tropical_fish" => "minecraft:tropicalfish",
        "zombified_piglin" => "minecraft:zombie_pigman",
        "villager" => "minecraft:villager_v2",
        "zombie_villager" => "minecraft:zombie_villager_v2",
        "spectral_arrow" => "minecraft:arrow",
        "furnace_minecart" | "spawner_minecart" => "minecraft:minecart",
        "giant" => "minecraft:zombie",
        "frostbite" => "minecraft:stray",
        "ice_ball" => "minecraft:snowball",
        "item_frame" | "glow_item_frame" | "block_display" | "item_display" | "text_display"
        | "interaction" | "marker" | "mannequin" => "minecraft:armor_stand",
        _ => return java.to_owned(),
    };
    mapped.to_owned()
}

// ============================================================================
// Biome Mapping (All 67 Java 26.3 Biomes -> BDS 1.26.66 Biomes)
// ============================================================================

fn build_biome_table(out_dir: &Path) -> Res<Vec<BiomeMapping>> {
    // Prefer exact Java synced `minecraft:worldgen/biome` registry order from
    // `data/synced_registries.json` so archive entry index == Java biome registry id.
    let mut names: Vec<String> = Vec::new();
    let synced_path = out_dir.join("data/synced_registries.json");
    if synced_path.is_file()
        && let Ok(text) = fs::read_to_string(&synced_path)
        && let Ok(root) = serde_json::from_str::<Value>(&text)
        && let Some(regs) = root.get("registries").and_then(Value::as_array)
        && let Some(biome_reg) = regs
            .iter()
            .find(|r| r.get("name").and_then(Value::as_str) == Some("minecraft:worldgen/biome"))
        && let Some(entries) = biome_reg.get("entries").and_then(Value::as_array)
    {
        for entry in entries {
            if let Some(nm) = entry.get("name").and_then(Value::as_str) {
                names.push(nm.to_owned());
            }
        }
    }
    if names.is_empty() {
        let biome_dir = out_dir.join("worldgen/worldgen/biome");
        if biome_dir.is_dir() {
            for entry in fs::read_dir(&biome_dir)
                .map_err(|e| format!("reading {}: {e}", biome_dir.display()))?
            {
                let p = entry.map_err(|e| format!("biome entry: {e}"))?.path();
                if p.extension().and_then(|s| s.to_str()) == Some("json")
                    && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
                {
                    names.push(format!("minecraft:{stem}"));
                }
            }
        }
        names.sort();
    }
    Ok(names
        .into_iter()
        .map(|java_name| {
            let (bedrock_name, bedrock_id) = map_java_biome(&java_name);
            BiomeMapping {
                java_name,
                bedrock_name: bedrock_name.to_owned(),
                bedrock_id,
            }
        })
        .collect())
}

fn map_java_biome(java: &str) -> (&'static str, u32) {
    match java {
        "minecraft:ocean" => ("minecraft:ocean", 0),
        "minecraft:plains" | "minecraft:the_void" => ("minecraft:plains", 1),
        "minecraft:desert" => ("minecraft:desert", 2),
        "minecraft:windswept_hills" => ("minecraft:extreme_hills", 3),
        "minecraft:forest" => ("minecraft:forest", 4),
        "minecraft:taiga" => ("minecraft:taiga", 5),
        "minecraft:swamp" => ("minecraft:swampland", 6),
        "minecraft:river" => ("minecraft:river", 7),
        "minecraft:nether_wastes" => ("minecraft:hell", 8),
        "minecraft:the_end"
        | "minecraft:end_barrens"
        | "minecraft:end_highlands"
        | "minecraft:end_midlands"
        | "minecraft:small_end_islands" => ("minecraft:the_end", 9),
        "minecraft:frozen_ocean" => ("minecraft:frozen_ocean", 10),
        "minecraft:frozen_river" => ("minecraft:frozen_river", 11),
        "minecraft:snowy_plains" => ("minecraft:ice_plains", 12),
        "minecraft:mushroom_fields" => ("minecraft:mushroom_island", 14),
        "minecraft:beach" => ("minecraft:beach", 16),
        "minecraft:jungle" => ("minecraft:jungle", 21),
        "minecraft:sparse_jungle" => ("minecraft:jungle_edge", 23),
        "minecraft:deep_ocean" => ("minecraft:deep_ocean", 24),
        "minecraft:stony_shore" => ("minecraft:stone_beach", 25),
        "minecraft:snowy_beach" => ("minecraft:cold_beach", 26),
        "minecraft:birch_forest" => ("minecraft:birch_forest", 27),
        "minecraft:dark_forest" => ("minecraft:roofed_forest", 29),
        "minecraft:snowy_taiga" => ("minecraft:cold_taiga", 30),
        "minecraft:old_growth_pine_taiga" => ("minecraft:mega_taiga", 32),
        "minecraft:windswept_forest" => ("minecraft:extreme_hills_plus_trees", 34),
        "minecraft:savanna" => ("minecraft:savanna", 35),
        "minecraft:savanna_plateau" => ("minecraft:savanna_plateau", 36),
        "minecraft:badlands" => ("minecraft:mesa", 37),
        "minecraft:wooded_badlands" => ("minecraft:mesa_plateau_stone", 38),
        "minecraft:warm_ocean" => ("minecraft:warm_ocean", 40),
        "minecraft:lukewarm_ocean" => ("minecraft:lukewarm_ocean", 42),
        "minecraft:deep_lukewarm_ocean" => ("minecraft:deep_lukewarm_ocean", 43),
        "minecraft:cold_ocean" => ("minecraft:cold_ocean", 44),
        "minecraft:deep_cold_ocean" => ("minecraft:deep_cold_ocean", 45),
        "minecraft:deep_frozen_ocean" => ("minecraft:deep_frozen_ocean", 47),
        "minecraft:bamboo_jungle" => ("minecraft:bamboo_jungle", 48),
        "minecraft:sunflower_plains" => ("minecraft:sunflower_plains", 129),
        "minecraft:windswept_gravelly_hills" => ("minecraft:extreme_hills_mutated", 131),
        "minecraft:flower_forest" => ("minecraft:flower_forest", 132),
        "minecraft:ice_spikes" | "minecraft:ice_caves" => ("minecraft:ice_plains_spikes", 140),
        "minecraft:old_growth_birch_forest" => ("minecraft:birch_forest_mutated", 155),
        "minecraft:old_growth_spruce_taiga" => ("minecraft:redwood_taiga_mutated", 160),
        "minecraft:windswept_savanna" => ("minecraft:savanna_mutated", 163),
        "minecraft:eroded_badlands" => ("minecraft:mesa_bryce", 165),
        "minecraft:soul_sand_valley" => ("minecraft:soulsand_valley", 178),
        "minecraft:crimson_forest" => ("minecraft:crimson_forest", 179),
        "minecraft:warped_forest" => ("minecraft:warped_forest", 180),
        "minecraft:basalt_deltas" => ("minecraft:basalt_deltas", 181),
        "minecraft:jagged_peaks" => ("minecraft:jagged_peaks", 182),
        "minecraft:frozen_peaks" => ("minecraft:frozen_peaks", 183),
        "minecraft:snowy_slopes" => ("minecraft:snowy_slopes", 184),
        "minecraft:grove" => ("minecraft:grove", 185),
        "minecraft:meadow" => ("minecraft:meadow", 186),
        "minecraft:lush_caves" => ("minecraft:lush_caves", 187),
        "minecraft:dripstone_caves" => ("minecraft:dripstone_caves", 188),
        "minecraft:stony_peaks" => ("minecraft:stony_peaks", 189),
        "minecraft:deep_dark" => ("minecraft:deep_dark", 190),
        "minecraft:mangrove_swamp" => ("minecraft:mangrove_swamp", 191),
        "minecraft:cherry_grove" => ("minecraft:cherry_grove", 192),
        "minecraft:pale_garden" => ("minecraft:pale_garden", 193),
        "minecraft:sulfur_caves" => ("minecraft:sulfur_caves", 194),
        "minecraft:dappled_forest" => ("minecraft:dappled_forest", 195),
        _ => ("minecraft:plains", 1),
    }
}

// ============================================================================
// Sounds, Particles, MobEffects, BlockEntities
// ============================================================================

type RegistryTables = (
    Vec<(String, String)>,
    Vec<(String, String)>,
    Vec<(String, u32)>,
    Vec<(String, String)>,
);

fn build_registry_tables(data_dir: &Path) -> Res<RegistryTables> {
    let text = fs::read_to_string(data_dir.join("registries.json"))
        .map_err(|e| format!("reading registries.json: {e}"))?;
    let root: Value =
        serde_json::from_str(&text).map_err(|e| format!("parsing registries.json: {e}"))?;

    let mut sounds = Vec::new();
    for key in registry_keys(&root, "minecraft:sound_event") {
        let mapped = map_java_sound(&key);
        sounds.push((key, mapped));
    }

    let mut particles = Vec::new();
    for key in registry_keys(&root, "minecraft:particle_type") {
        let mapped = map_java_particle(&key);
        particles.push((key, mapped));
    }

    let mut mob_effects = Vec::new();
    for key in registry_keys(&root, "minecraft:mob_effect") {
        let id = map_java_mob_effect(&key);
        mob_effects.push((key, id));
    }

    let mut block_entities = Vec::new();
    for key in registry_keys(&root, "minecraft:block_entity_type") {
        let mapped = map_java_block_entity(&key);
        block_entities.push((key, mapped));
    }

    Ok((sounds, particles, mob_effects, block_entities))
}

fn registry_keys(root: &Value, reg_name: &str) -> Vec<String> {
    let mut keys: Vec<String> = root
        .get(reg_name)
        .and_then(|r| r.get("entries"))
        .and_then(Value::as_object)
        .map(|obj| obj.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    keys
}

fn map_java_sound(java: &str) -> String {
    let short = java.strip_prefix("minecraft:").unwrap_or(java);
    match short {
        "entity.player.hurt" => return "game.player.hurt".to_owned(),
        "entity.player.death" => return "game.player.die".to_owned(),
        "entity.player.attack.crit"
        | "entity.player.attack.strong"
        | "entity.player.attack.knockback"
        | "entity.player.attack.sweep" => return "game.player.attack.strong".to_owned(),
        "entity.player.attack.nodamage" => return "game.player.attack.nodamage".to_owned(),
        "entity.player.levelup" => return "random.levelup".to_owned(),
        "entity.experience_orb.pickup" => return "random.orb".to_owned(),
        "entity.item.pickup" => return "random.pop".to_owned(),
        "entity.item.break" => return "random.break".to_owned(),
        "entity.generic.eat" => return "random.eat".to_owned(),
        "entity.generic.drink" => return "random.drink".to_owned(),
        "entity.generic.explode" => return "random.explode".to_owned(),
        "entity.generic.splash" => return "random.splash".to_owned(),
        "entity.generic.swim" => return "random.swim".to_owned(),
        "entity.arrow.shoot" => return "random.bow".to_owned(),
        "entity.arrow.hit" | "entity.arrow.hit_player" => return "random.bowhit".to_owned(),
        "entity.tnt.primed" => return "random.fuse".to_owned(),
        "block.chest.open" => return "random.chestopen".to_owned(),
        "block.chest.close" => return "random.chestclosed".to_owned(),
        "block.wooden_door.open" | "block.iron_door.open" => return "random.door_open".to_owned(),
        "block.wooden_door.close" | "block.iron_door.close" => return "random.door_close".to_owned(),
        "block.anvil.use" => return "random.anvil_use".to_owned(),
        "block.anvil.land" => return "random.anvil_land".to_owned(),
        "block.anvil.break" => return "random.anvil_break".to_owned(),
        "ui.button.click" => return "random.click".to_owned(),
        "ui.toast.challenge_complete" => return "random.toast".to_owned(),
        "item.totem.use" => return "random.totem".to_owned(),
        "item.shield.block" => return "item.shield.block".to_owned(),
        _ => {}
    }
    if let Some(rest) = short.strip_prefix("block.") {
        let parts: Vec<&str> = rest.split('.').collect();
        if parts.len() == 2 {
            return match parts[1] {
                "break" => format!("dig.{}", parts[0]),
                "place" => format!("use.{}", parts[0]),
                "step" => format!("step.{}", parts[0]),
                "hit" => format!("hit.{}", parts[0]),
                "fall" => format!("fall.{}", parts[0]),
                _ => short.to_owned(),
            };
        }
    }
    if let Some(rest) = short.strip_prefix("entity.") {
        return format!("mob.{rest}");
    }
    short.to_owned()
}

fn map_java_particle(java: &str) -> String {
    let short = java.strip_prefix("minecraft:").unwrap_or(java);
    let mapped = match short {
        "flame" => "minecraft:basic_flame_particle",
        "smoke" => "minecraft:basic_smoke_particle",
        "large_smoke" => "minecraft:large_smoke",
        "crit" => "minecraft:critical_hit_emitter",
        "enchanted_hit" => "minecraft:magic_critical_hit_emitter",
        "heart" => "minecraft:heart_particle",
        "angry_villager" => "minecraft:villager_angry",
        "happy_villager" => "minecraft:villager_happy",
        "portal" => "minecraft:basic_portal_particle",
        "explosion" => "minecraft:large_explosion",
        "explosion_emitter" => "minecraft:huge_explosion_emitter",
        "bubble" => "minecraft:basic_bubble_particle",
        "splash" => "minecraft:water_splash_particle",
        "lava" => "minecraft:lava_particle",
        "effect" | "entity_effect" | "instant_effect" => "minecraft:mobspell_emitter",
        "enchant" => "minecraft:enchanting_table_particle",
        "end_rod" => "minecraft:endrod",
        "campfire_cosy_smoke" => "minecraft:campfire_smoke_particle",
        "campfire_signal_smoke" => "minecraft:campfire_tall_smoke_particle",
        "soul_fire_flame" => "minecraft:blue_flame_particle",
        "note" => "minecraft:note_particle",
        "snowflake" => "minecraft:snowflake_particle",
        "totem_of_undying" => "minecraft:totem_particle",
        "damage_indicator" => "minecraft:heart_particle",
        "sweep_attack" => "minecraft:critical_hit_emitter",
        "dust" => "minecraft:redstone_ore_dust_particle",
        _ => return format!("minecraft:{short}_particle"),
    };
    mapped.to_owned()
}

fn map_java_mob_effect(java: &str) -> u32 {
    match java {
        "minecraft:speed" => 1,
        "minecraft:slowness" => 2,
        "minecraft:haste" => 3,
        "minecraft:mining_fatigue" => 4,
        "minecraft:strength" => 5,
        "minecraft:instant_health" => 6,
        "minecraft:instant_damage" => 7,
        "minecraft:jump_boost" => 8,
        "minecraft:nausea" => 9,
        "minecraft:regeneration" => 10,
        "minecraft:resistance" => 11,
        "minecraft:fire_resistance" => 12,
        "minecraft:water_breathing" => 13,
        "minecraft:invisibility" => 14,
        "minecraft:blindness" => 15,
        "minecraft:night_vision" => 16,
        "minecraft:hunger" => 17,
        "minecraft:weakness" => 18,
        "minecraft:poison" => 19,
        "minecraft:wither" => 20,
        "minecraft:health_boost" => 21,
        "minecraft:absorption" => 22,
        "minecraft:saturation" => 23,
        "minecraft:levitation" => 24,
        "minecraft:conduit_power" => 26,
        "minecraft:slow_falling" => 27,
        "minecraft:bad_omen" => 28,
        "minecraft:hero_of_the_village" => 29,
        "minecraft:darkness" => 30,
        "minecraft:trial_omen" => 31,
        "minecraft:wind_charged" => 32,
        "minecraft:weaving" => 33,
        "minecraft:oozing" => 34,
        "minecraft:infested" => 35,
        "minecraft:raid_omen" => 36,
        "minecraft:glowing" => 16, // Bedrock has no Glowing effect; map safely
        "minecraft:dolphins_grace" => 1,
        "minecraft:luck" | "minecraft:unluck" => 23,
        "minecraft:breath_of_the_nautilus" => 13,
        _ => 1,
    }
}

fn map_java_block_entity(java: &str) -> String {
    let short = java.strip_prefix("minecraft:").unwrap_or(java);
    let mapped = match short {
        "mob_spawner" => "MobSpawner",
        "command_block" => "CommandBlock",
        "end_gateway" => "EndGateway",
        "end_portal" => "EndPortal",
        "shulker_box" => "ShulkerBox",
        "ender_chest" => "EnderChest",
        "trapped_chest" => "Chest",
        "jukebox" => "Jukebox",
        "enchanting_table" => "EnchantTable",
        "brewing_stand" => "BrewingStand",
        "daylight_detector" => "DaylightDetector",
        "skull" => "Skull",
        "sign" => "Sign",
        "hanging_sign" => "HangingSign",
        "blast_furnace" => "BlastFurnace",
        "chiseled_bookshelf" => "ChiseledBookshelf",
        "decorated_pot" => "DecoratedPot",
        "trial_spawner" => "TrialSpawner",
        "creaking_heart" => "CreakingHeart",
        "sculk_sensor" => "SculkSensor",
        "calibrated_sculk_sensor" => "CalibratedSculkSensor",
        "sculk_catalyst" => "SculkCatalyst",
        "sculk_shrieker" => "SculkShrieker",
        "brushable_block" => "BrushableBlock",
        "flower_pot" => "FlowerPot",
        "soul_campfire" => "Campfire",
        "structure_block" => "StructureBlock",
        "jigsaw" => "JigsawBlock",
        "piston" => "PistonArm",
        _ => return to_pascal_case(short),
    };
    mapped.to_owned()
}

fn to_pascal_case(snake: &str) -> String {
    let mut out = String::with_capacity(snake.len());
    for part in snake.split('_') {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            out.push_str(chars.as_str());
        }
    }
    out
}

// ============================================================================
// Binary Codec (`BCBM` v1, zlib-compressed)
// ============================================================================

impl BedrockMappingsArchive {
    pub fn encode_zlib(&self) -> Res<Vec<u8>> {
        let mut raw = Vec::with_capacity(512 * 1024);

        // Header
        raw.extend_from_slice(BCBM_MAGIC);
        raw.extend_from_slice(&self.format_version.to_le_bytes());
        raw.extend_from_slice(&self.bedrock_protocol.to_le_bytes());
        write_str(&mut raw, &self.bedrock_version)?;
        raw.extend_from_slice(&self.java_protocol.to_le_bytes());

        // Section 1: BlockStates
        raw.extend_from_slice(&(self.block_states.len() as u32).to_le_bytes());
        for bs in &self.block_states {
            raw.extend_from_slice(&bs.bedrock_runtime_id.to_le_bytes());
            raw.push(u8::from(bs.is_waterlogged));
        }

        // Section 2: JavaItems
        raw.extend_from_slice(&(self.java_items.len() as u32).to_le_bytes());
        for it in &self.java_items {
            raw.extend_from_slice(&it.network_id.to_le_bytes());
            raw.extend_from_slice(&it.block_runtime_id.to_le_bytes());
            raw.push(u8::from(it.component_based));
            write_str(&mut raw, &it.name)?;
        }

        // Section 3: ItemRegistry
        raw.extend_from_slice(&(self.item_registry.len() as u32).to_le_bytes());
        for e in &self.item_registry {
            write_str(&mut raw, &e.name)?;
            raw.extend_from_slice(&e.runtime_id.to_le_bytes());
            raw.push(u8::from(e.component_based));
            raw.extend_from_slice(&e.version.to_le_bytes());
        }

        // Section 4: Entities
        raw.extend_from_slice(&(self.entities.len() as u32).to_le_bytes());
        for e in &self.entities {
            write_str(&mut raw, e)?;
        }

        // Section 5: Biomes
        raw.extend_from_slice(&(self.biomes.len() as u32).to_le_bytes());
        for b in &self.biomes {
            write_str(&mut raw, &b.java_name)?;
            write_str(&mut raw, &b.bedrock_name)?;
            raw.extend_from_slice(&b.bedrock_id.to_le_bytes());
        }

        // Section 6: Sounds
        raw.extend_from_slice(&(self.sounds.len() as u32).to_le_bytes());
        for (j, b) in &self.sounds {
            write_str(&mut raw, j)?;
            write_str(&mut raw, b)?;
        }

        // Section 7: Particles
        raw.extend_from_slice(&(self.particles.len() as u32).to_le_bytes());
        for (j, b) in &self.particles {
            write_str(&mut raw, j)?;
            write_str(&mut raw, b)?;
        }

        // Section 8: MobEffects
        raw.extend_from_slice(&(self.mob_effects.len() as u32).to_le_bytes());
        for (j, id) in &self.mob_effects {
            write_str(&mut raw, j)?;
            raw.extend_from_slice(&id.to_le_bytes());
        }

        // Section 9: BlockEntities
        raw.extend_from_slice(&(self.block_entities.len() as u32).to_le_bytes());
        for (j, b) in &self.block_entities {
            write_str(&mut raw, j)?;
            write_str(&mut raw, b)?;
        }

        // Section 10: Raw BDS blobs
        write_blob(&mut raw, &self.biome_definition_list_blob);
        write_blob(&mut raw, &self.creative_content_blob);
        write_blob(&mut raw, &self.available_actor_identifiers_blob);

        let mut enc = ZlibEncoder::new(Vec::with_capacity(raw.len() / 3), Compression::default());
        enc.write_all(&raw)
            .map_err(|e| format!("zlib compress failed: {e}"))?;
        enc.finish()
            .map_err(|e| format!("zlib finish failed: {e}"))
    }

    pub fn decode_zlib(compressed: &[u8]) -> Res<Self> {
        let mut dec = ZlibDecoder::new(compressed);
        let mut raw = Vec::new();
        dec.read_to_end(&mut raw)
            .map_err(|e| format!("zlib decompress failed: {e}"))?;

        let mut pos = 0usize;
        if raw.get(0..4) != Some(BCBM_MAGIC.as_slice()) {
            return Err("invalid BCBM magic header".into());
        }
        pos += 4;
        let format_version = read_u32(&raw, &mut pos)?;
        if format_version != BCBM_FORMAT_VERSION {
            return Err(format!("unsupported BCBM format version {format_version}"));
        }
        let bedrock_protocol = read_i32(&raw, &mut pos)?;
        let bedrock_version = read_str(&raw, &mut pos)?;
        let java_protocol = read_i32(&raw, &mut pos)?;

        let bs_count = read_u32(&raw, &mut pos)? as usize;
        let mut block_states = Vec::with_capacity(bs_count);
        for _ in 0..bs_count {
            let bedrock_runtime_id = read_u32(&raw, &mut pos)?;
            let flags = read_u8(&raw, &mut pos)?;
            block_states.push(BlockStateMapping {
                bedrock_runtime_id,
                is_waterlogged: (flags & 1) != 0,
            });
        }

        let ji_count = read_u32(&raw, &mut pos)? as usize;
        let mut java_items = Vec::with_capacity(ji_count);
        for _ in 0..ji_count {
            let network_id = read_i16(&raw, &mut pos)?;
            let block_runtime_id = read_i32(&raw, &mut pos)?;
            let component_based = read_u8(&raw, &mut pos)? != 0;
            let name = read_str(&raw, &mut pos)?;
            java_items.push(JavaItemMapping {
                network_id,
                block_runtime_id,
                component_based,
                name,
            });
        }

        let ir_count = read_u32(&raw, &mut pos)? as usize;
        let mut item_registry = Vec::with_capacity(ir_count);
        for _ in 0..ir_count {
            let name = read_str(&raw, &mut pos)?;
            let runtime_id = read_i16(&raw, &mut pos)?;
            let component_based = read_u8(&raw, &mut pos)? != 0;
            let version = read_i32(&raw, &mut pos)?;
            item_registry.push(BdsItemRegistryEntry {
                name,
                runtime_id,
                component_based,
                version,
            });
        }

        let ent_count = read_u32(&raw, &mut pos)? as usize;
        let mut entities = Vec::with_capacity(ent_count);
        for _ in 0..ent_count {
            entities.push(read_str(&raw, &mut pos)?);
        }

        let biome_count = read_u32(&raw, &mut pos)? as usize;
        let mut biomes = Vec::with_capacity(biome_count);
        for _ in 0..biome_count {
            let java_name = read_str(&raw, &mut pos)?;
            let bedrock_name = read_str(&raw, &mut pos)?;
            let bedrock_id = read_u32(&raw, &mut pos)?;
            biomes.push(BiomeMapping {
                java_name,
                bedrock_name,
                bedrock_id,
            });
        }

        let sound_count = read_u32(&raw, &mut pos)? as usize;
        let mut sounds = Vec::with_capacity(sound_count);
        for _ in 0..sound_count {
            sounds.push((read_str(&raw, &mut pos)?, read_str(&raw, &mut pos)?));
        }

        let particle_count = read_u32(&raw, &mut pos)? as usize;
        let mut particles = Vec::with_capacity(particle_count);
        for _ in 0..particle_count {
            particles.push((read_str(&raw, &mut pos)?, read_str(&raw, &mut pos)?));
        }

        let effect_count = read_u32(&raw, &mut pos)? as usize;
        let mut mob_effects = Vec::with_capacity(effect_count);
        for _ in 0..effect_count {
            mob_effects.push((read_str(&raw, &mut pos)?, read_u32(&raw, &mut pos)?));
        }

        let be_count = read_u32(&raw, &mut pos)? as usize;
        let mut block_entities = Vec::with_capacity(be_count);
        for _ in 0..be_count {
            block_entities.push((read_str(&raw, &mut pos)?, read_str(&raw, &mut pos)?));
        }

        let biome_definition_list_blob = read_blob(&raw, &mut pos)?;
        let creative_content_blob = read_blob(&raw, &mut pos)?;
        let available_actor_identifiers_blob = read_blob(&raw, &mut pos)?;

        Ok(Self {
            format_version,
            bedrock_protocol,
            bedrock_version,
            java_protocol,
            block_states,
            java_items,
            item_registry,
            entities,
            biomes,
            sounds,
            particles,
            mob_effects,
            block_entities,
            biome_definition_list_blob,
            creative_content_blob,
            available_actor_identifiers_blob,
        })
    }
}

fn write_str(out: &mut Vec<u8>, s: &str) -> Res<()> {
    let len = u16::try_from(s.len()).map_err(|_| format!("string too long ({} bytes)", s.len()))?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

fn write_blob(out: &mut Vec<u8>, blob: &[u8]) {
    out.extend_from_slice(&(blob.len() as u32).to_le_bytes());
    out.extend_from_slice(blob);
}

fn read_u8(raw: &[u8], pos: &mut usize) -> Res<u8> {
    let b = *raw.get(*pos).ok_or("EOF reading u8")?;
    *pos += 1;
    Ok(b)
}

fn read_i16(raw: &[u8], pos: &mut usize) -> Res<i16> {
    let s = raw.get(*pos..*pos + 2).ok_or("EOF reading i16")?;
    *pos += 2;
    Ok(i16::from_le_bytes([s[0], s[1]]))
}

fn read_u32(raw: &[u8], pos: &mut usize) -> Res<u32> {
    let s = raw.get(*pos..*pos + 4).ok_or("EOF reading u32")?;
    *pos += 4;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_i32(raw: &[u8], pos: &mut usize) -> Res<i32> {
    let s = raw.get(*pos..*pos + 4).ok_or("EOF reading i32")?;
    *pos += 4;
    Ok(i32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_str(raw: &[u8], pos: &mut usize) -> Res<String> {
    let s = raw.get(*pos..*pos + 2).ok_or("EOF reading str len")?;
    *pos += 2;
    let len = u16::from_le_bytes([s[0], s[1]]) as usize;
    let bytes = raw.get(*pos..*pos + len).ok_or("EOF reading str bytes")?;
    *pos += len;
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| "invalid UTF-8 in BCBM string".into())
}

fn read_blob(raw: &[u8], pos: &mut usize) -> Res<Vec<u8>> {
    let len = read_u32(raw, pos)? as usize;
    let bytes = raw.get(*pos..*pos + len).ok_or("EOF reading blob")?;
    *pos += len;
    Ok(bytes.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_bedrock_pin_parses_with_real_sha256() {
        let pin = load_bedrock_version_pin(None, DEFAULT_BEDROCK_VERSION).expect("load pin");
        assert_eq!(pin.id, "1.26.66.1");
        assert_eq!(pin.game_version, "1.26.66");
        assert_eq!(pin.protocol, 2225);
        assert_eq!(pin.windows_zip_sha256.len(), 64);
        assert_eq!(pin.linux_zip_sha256.len(), 64);
    }

    #[test]
    fn block_state_hash_distinguishes_properties_and_waterlogging() {
        let top = translate_java_block_state(
            "minecraft:oak_slab",
            &[("type", "top"), ("waterlogged", "true")],
        );
        let bottom = translate_java_block_state(
            "minecraft:oak_slab",
            &[("type", "bottom"), ("waterlogged", "false")],
        );
        let double = translate_java_block_state(
            "minecraft:oak_slab",
            &[("type", "double"), ("waterlogged", "false")],
        );
        assert!(top.is_waterlogged);
        assert!(!bottom.is_waterlogged);
        assert_ne!(top.bedrock_runtime_id, bottom.bedrock_runtime_id);
        assert_ne!(top.bedrock_runtime_id, double.bedrock_runtime_id);

        let stair_n = translate_java_block_state(
            "minecraft:cobblestone_stairs",
            &[("facing", "north"), ("half", "bottom")],
        );
        let stair_s = translate_java_block_state(
            "minecraft:cobblestone_stairs",
            &[("facing", "south"), ("half", "top")],
        );
        assert_ne!(stair_n.bedrock_runtime_id, stair_s.bedrock_runtime_id);
    }

    #[test]
    fn archive_roundtrip_encode_decode() {
        let orig = BedrockMappingsArchive {
            format_version: BCBM_FORMAT_VERSION,
            bedrock_protocol: 2225,
            bedrock_version: "1.26.66".to_owned(),
            java_protocol: JAVA_PROTOCOL_VERSION,
            block_states: vec![
                BlockStateMapping {
                    bedrock_runtime_id: bedrock_block_state_hash("minecraft:air", &BTreeMap::new()),
                    is_waterlogged: false,
                },
                BlockStateMapping {
                    bedrock_runtime_id: bedrock_block_state_hash("minecraft:stone", &BTreeMap::new()),
                    is_waterlogged: true,
                },
            ],
            java_items: vec![JavaItemMapping {
                network_id: 1,
                block_runtime_id: 42,
                component_based: false,
                name: "minecraft:stone".to_owned(),
            }],
            item_registry: vec![BdsItemRegistryEntry {
                name: "minecraft:stone".to_owned(),
                runtime_id: 1,
                component_based: false,
                version: 2,
            }],
            entities: vec!["minecraft:zombie".to_owned(), "minecraft:villager_v2".to_owned()],
            biomes: vec![BiomeMapping {
                java_name: "minecraft:plains".to_owned(),
                bedrock_name: "minecraft:plains".to_owned(),
                bedrock_id: 1,
            }],
            sounds: vec![("minecraft:entity.player.hurt".to_owned(), "game.player.hurt".to_owned())],
            particles: vec![("minecraft:flame".to_owned(), "minecraft:basic_flame_particle".to_owned())],
            mob_effects: vec![("minecraft:speed".to_owned(), 1)],
            block_entities: vec![("minecraft:chest".to_owned(), "Chest".to_owned())],
            biome_definition_list_blob: vec![1, 2, 3],
            creative_content_blob: vec![4, 5],
            available_actor_identifiers_blob: vec![6, 7, 8, 9],
        };
        let bytes = orig.encode_zlib().expect("encode");
        let decoded = BedrockMappingsArchive::decode_zlib(&bytes).expect("decode");
        assert_eq!(orig, decoded);
    }

    #[test]
    fn item_name_mappings_fix_nether_brick_stone_stairs_signs_and_straw_bed() {
        assert_eq!(
            map_java_item_name_to_bedrock("minecraft:nether_brick"),
            "minecraft:netherbrick"
        );
        assert_eq!(
            map_java_item_name_to_bedrock("minecraft:nether_bricks"),
            "minecraft:nether_brick"
        );
        assert_eq!(
            map_java_item_name_to_bedrock("minecraft:stone_stairs"),
            "minecraft:normal_stone_stairs"
        );
        assert_eq!(
            map_java_item_name_to_bedrock("minecraft:cobblestone_stairs"),
            "minecraft:stone_stairs"
        );
        assert_eq!(
            map_java_item_name_to_bedrock("minecraft:oak_sign"),
            "minecraft:oak_sign"
        );
        assert_eq!(
            map_java_item_name_to_bedrock("minecraft:straw_bed"),
            "minecraft:straw_bed"
        );
        assert_eq!(
            map_java_item_name_to_bedrock("minecraft:red_bed"),
            "minecraft:bed"
        );
    }
}
