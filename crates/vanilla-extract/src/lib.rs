//! `beichen-extract-vanilla` — EULA-compliant extractor of local Minecraft server
//! assets from Mojang's official server JAR, plus git EULA compliance auditor.
//!
//! Zero dependencies on game crates (`mc-data`, `mc-worldgen`, etc.), so it compiles
//! and runs immediately on a fresh git checkout containing zero Mojang assets:
//!
//! ```sh
//! cargo run -p beichen-vanilla-extract -- extract --accept-eula
//! cargo run -p beichen-vanilla-extract -- check-eula
//! ```

pub mod bedrock;
pub mod eula_audit;
mod zip_reader;

pub use bedrock::{BedrockExtractOptions, BedrockMappingsArchive, extract_bedrock_to_runtime_dir};

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha1::{Digest as _, Sha1};
use sha2::Sha256;

pub type Res<T> = Result<T, String>;

const DEFAULT_VERSION: &str = "26.4.1";
const MOJANG_EULA_URL: &str = "https://aka.ms/MinecraftEULA";
const STAMP_FILE: &str = ".vanilla-assets-stamp.json";

const EMBEDDED_VERSION_DEFAULT: &str = include_str!("../../../versions/26.4.1.toml");
const EMBEDDED_EXTRACTOR_JAVA: &str = include_str!("../../../tools/extractor/Extractor.java");
const EMBEDDED_BOOTSTRAP_JAVA: &str = include_str!("../../../tools/extractor/VanillaBootstrap.java");
const EMBEDDED_TOOL_DUMP_JAVA: &str = include_str!("../../../tools/extractor/RequiresCorrectToolDump.java");

#[derive(Debug, Clone)]
pub struct ExtractOptions {
    pub out_dir: PathBuf,
    pub version: String,
    pub accept_eula: bool,
    pub jar: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
    pub no_download: bool,
    pub force: bool,
    pub legacy_crates_assets: bool,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            out_dir: PathBuf::from("vanilla-data"),
            version: DEFAULT_VERSION.to_owned(),
            accept_eula: false,
            jar: None,
            cache_dir: None,
            no_download: false,
            force: false,
            legacy_crates_assets: false,
        }
    }
}

const WORLDGEN_JSON_KINDS: [&str; 17] = [
    "biome",
    "block_state_provider",
    "carver",
    "density_function",
    "feature",
    "flat_level_generator_preset",
    "material_condition",
    "material_rule",
    "multi_noise_biome_source_parameter_list",
    "noise",
    "noise_settings",
    "placed_feature",
    "processor_list",
    "structure",
    "structure_set",
    "template_pool",
    "world_preset",
];

const DIMENSIONS: [&str; 3] = [
    "minecraft:overworld",
    "minecraft:the_nether",
    "minecraft:the_end",
];

const BIOME_GAMEPLAY_KEYS: [&str; 3] = [
    "minecraft:gameplay/can_pillager_patrol_spawn",
    "minecraft:gameplay/increased_fire_burnout",
    "minecraft:gameplay/snow_golem_melts",
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VersionPin {
    id: String,
    server_jar_url: String,
    server_jar_sha1: String,
    #[allow(dead_code)]
    protocol: u32,
    #[allow(dead_code)]
    world_version: u32,
    #[allow(dead_code)]
    pack_resource: String,
    #[allow(dead_code)]
    pack_data: String,
    java_major: u32,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct ExtractStamp {
    version: String,
    server_jar_sha1: String,
    format: u32,
}

const STAMP_FORMAT: u32 = 2;

pub fn check_eula(root: &Path) -> Res<i32> {
    eula_audit::check_eula(root)
}

pub fn usage() -> i32 {
    eprintln!(
        "beichen-extract-vanilla — EULA-compliant local vanilla asset extractor\n\
         \n\
         USAGE:\n\
         \tcargo run -p beichen-vanilla-extract -- extract --accept-eula [OPTIONS]\n\
         \tcargo run -p beichen-vanilla-extract -- extract-bedrock --accept-eula [OPTIONS]\n\
         \tcargo run -p beichen-vanilla-extract -- check-eula\n\
         \tcargo run -p beichen-vanilla-extract -- status [--out <dir>]\n\
         \n\
         EXTRACT OPTIONS:\n\
         \t--accept-eula          Confirm acceptance of the Minecraft EULA ({MOJANG_EULA_URL})\n\
         \t                       (also accepted via BEICHEN_ACCEPT_EULA=1 or eula.txt eula=true)\n\
         \t--out <dir>            Output directory for runtime assets (default: ./vanilla-data)\n\
         \t--version <id>         Minecraft version pin under versions/<id>.toml (default: {DEFAULT_VERSION})\n\
         \t--jar <path>           Use an existing official server-<id>.jar (SHA-1 verified)\n\
         \t--vanilla-dir <path>   Reuse/stage cache directory (default: .vanilla if present, else .vanilla-cache/<id>)\n\
         \t--no-download          Fail instead of downloading the official server JAR from Mojang\n\
         \t--force                Re-extract all assets even if the stamp matches\n\
         \t--crates-assets        Also populate legacy crates/*/assets/ directories inside a repo checkout\n"
    );
    2
}

pub fn run_cli(args: &[String]) -> Res<i32> {
    let repo = optional_repo_root();
    match args.first().map(String::as_str) {
        Some("extract") => cmd_extract(repo.as_deref(), &args[1..]),
        Some("extract-bedrock") => bedrock::cmd_extract_bedrock(repo.as_deref(), &args[1..]),
        Some("check-eula") => {
            let root = repo.ok_or("check-eula must be run inside a BeichenMC git checkout")?;
            eula_audit::check_eula(&root)
        }
        Some("status") => cmd_status(repo.as_deref(), &args[1..]),
        Some("-h" | "--help" | "help") | None => Ok(usage()),
        Some(flag) if flag.starts_with("--") => cmd_extract(repo.as_deref(), args),
        Some(other) => Err(format!("unknown subcommand '{other}' (expected extract, extract-bedrock, check-eula, or status)")),
    }
}

fn optional_repo_root() -> Option<PathBuf> {
    if let Ok(mut dir) = env::current_dir() {
        loop {
            if dir.join("crates/data").is_dir() && dir.join("versions").is_dir() {
                return Some(dir);
            }
            if !dir.pop() {
                break;
            }
        }
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir.parent().and_then(Path::parent)?;
    if root.join("crates/data").is_dir() && root.join("versions").is_dir() {
        Some(root.to_path_buf())
    } else {
        None
    }
}

fn runtime_sentinels() -> [&'static str; 12] {
    [
        "meta.json",
        "data/blocks.json",
        "data/en_us.json",
        "loot/smelting.json",
        "loot/requires_correct_tool.txt",
        "advancements/advancement/story/root.json",
        "worldgen/dimension/overworld.json",
        "world/dimension_types.json",
        "world/timelines.json",
        "menu/recipes.json",
        "menu/enchant_tags.json",
        "player/entity_metadata.json",
    ]
}

pub fn is_runtime_data_ready(out_dir: &Path) -> bool {
    runtime_sentinels().iter().all(|rel| out_dir.join(rel).is_file())
}

fn cmd_status(repo_root: Option<&Path>, args: &[String]) -> Res<i32> {
    let mut out_override: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                i += 1;
                out_override = Some(PathBuf::from(args.get(i).ok_or("--out requires a path")?));
            }
            other => return Err(format!("unknown status option '{other}'")),
        }
        i += 1;
    }
    let out_dir = resolve_default_out_dir(repo_root, out_override);
    let stamp_path = out_dir.join(STAMP_FILE);
    let missing: Vec<&str> = runtime_sentinels()
        .iter()
        .copied()
        .filter(|rel| !out_dir.join(rel).is_file())
        .collect();
    if missing.is_empty() {
        let info = fs::read_to_string(&stamp_path)
            .ok()
            .and_then(|s| serde_json::from_str::<ExtractStamp>(&s).ok());
        if let Some(st) = info {
            println!(
                "Vanilla runtime assets READY at {} (version {}, jar sha1 {}...).",
                out_dir.display(),
                st.version,
                &st.server_jar_sha1[..12.min(st.server_jar_sha1.len())]
            );
        } else {
            println!(
                "Vanilla runtime assets READY at {} (all sentinel files present; no stamp file).",
                out_dir.display()
            );
        }
        Ok(0)
    } else {
        println!(
            "Vanilla runtime assets MISSING at {} ({} sentinel file(s) absent, e.g. {}).",
            out_dir.display(),
            missing.len(),
            missing[0]
        );
        println!("Run: cargo run -p beichen-vanilla-extract -- extract --accept-eula");
        Ok(1)
    }
}

fn resolve_default_out_dir(repo_root: Option<&Path>, out_override: Option<PathBuf>) -> PathBuf {
    if let Some(p) = out_override {
        return p;
    }
    if let Ok(env_dir) = env::var("BEICHEN_DATA_DIR")
        && !env_dir.trim().is_empty()
    {
        return PathBuf::from(env_dir);
    }
    if let Some(root) = repo_root {
        return root.join("vanilla-data");
    }
    PathBuf::from("vanilla-data")
}

pub fn is_eula_accepted(root: &Path, cli_flag: bool) -> bool {
    if cli_flag {
        return true;
    }
    if matches!(
        env::var("BEICHEN_ACCEPT_EULA").as_deref(),
        Ok("1" | "true" | "TRUE" | "yes" | "YES")
    ) {
        return true;
    }
    for candidate in [root.join("eula.txt"), PathBuf::from("eula.txt")] {
        if let Ok(text) = fs::read_to_string(&candidate) {
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = trimmed.split_once('=')
                    && k.trim().eq_ignore_ascii_case("eula")
                    && v.trim().eq_ignore_ascii_case("true")
                {
                    return true;
                }
            }
        }
    }
    false
}

fn validate_version_id(version_id: &str) -> Res<()> {
    if version_id.is_empty()
        || version_id.starts_with('.')
        || version_id.contains("..")
        || !version_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(format!("invalid --version id `{version_id}`"));
    }
    Ok(())
}

fn load_version_pin(repo_root: Option<&Path>, version_id: &str) -> Res<VersionPin> {
    validate_version_id(version_id)?;
    let candidates: Vec<PathBuf> = [
        repo_root.map(|r| r.join("versions").join(format!("{version_id}.toml"))),
        Some(PathBuf::from("versions").join(format!("{version_id}.toml"))),
    ]
    .into_iter()
    .flatten()
    .collect();
    for pin_path in &candidates {
        if pin_path.is_file() {
            let pin_text = fs::read_to_string(pin_path)
                .map_err(|e| format!("reading {}: {e}", pin_path.display()))?;
            let pin: VersionPin = toml::from_str(&pin_text)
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
    if version_id == DEFAULT_VERSION {
        let pin: VersionPin = toml::from_str(EMBEDDED_VERSION_DEFAULT)
            .map_err(|e| format!("parsing embedded versions/{DEFAULT_VERSION}.toml: {e}"))?;
        return Ok(pin);
    }
    Err(format!("missing version pin versions/{version_id}.toml"))
}

fn resolve_extractor_java(
    repo_root: Option<&Path>,
    cache_dir: &Path,
    filename: &str,
    embedded: &str,
) -> Res<PathBuf> {
    if let Some(root) = repo_root {
        let candidate = root.join("tools/extractor").join(filename);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    let src_dir = cache_dir.join(".extractor-src");
    fs::create_dir_all(&src_dir).map_err(|e| format!("mkdir {}: {e}", src_dir.display()))?;
    let dst = src_dir.join(filename);
    let needs_write = fs::read_to_string(&dst).ok().as_deref() != Some(embedded);
    if needs_write {
        fs::write(&dst, embedded).map_err(|e| format!("write {}: {e}", dst.display()))?;
    }
    Ok(dst)
}

fn cmd_extract(repo_root: Option<&Path>, args: &[String]) -> Res<i32> {
    let mut opts = ExtractOptions::default();
    let mut out_override: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--accept-eula" => opts.accept_eula = true,
            "--no-download" => opts.no_download = true,
            "--force" => opts.force = true,
            "--crates-assets" => opts.legacy_crates_assets = true,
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
                    .ok_or("--version requires a release id (e.g. 26.4.1)")?
                    .clone();
            }
            "--jar" => {
                i += 1;
                opts.jar = Some(PathBuf::from(
                    args.get(i).ok_or("--jar requires a path")?,
                ));
            }
            "--vanilla-dir" => {
                i += 1;
                opts.cache_dir = Some(PathBuf::from(
                    args.get(i).ok_or("--vanilla-dir requires a path")?,
                ));
            }
            "-h" | "--help" => return Ok(usage()),
            other => return Err(format!("unknown option '{other}'")),
        }
        i += 1;
    }

    opts.out_dir = resolve_default_out_dir(repo_root, out_override);

    let eula_root = repo_root.unwrap_or_else(|| Path::new("."));
    if !is_eula_accepted(eula_root, opts.accept_eula) {
        eprintln!(
            "Minecraft EULA acceptance is required before downloading or extracting\n\
             official Minecraft server data.\n\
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

    extract_to_runtime_dir_with_repo(repo_root, &opts)?;
    Ok(0)
}

pub fn extract_to_runtime_dir(opts: &ExtractOptions) -> Res<()> {
    let repo = optional_repo_root();
    extract_to_runtime_dir_with_repo(repo.as_deref(), opts)
}

fn extract_to_runtime_dir_with_repo(
    repo_root: Option<&Path>,
    opts: &ExtractOptions,
) -> Res<()> {
    let eula_root = repo_root.unwrap_or_else(|| Path::new("."));
    if !is_eula_accepted(eula_root, opts.accept_eula) {
        return Err(format!(
            "Minecraft EULA acceptance is required ({MOJANG_EULA_URL}). Pass --accept-eula, set BEICHEN_ACCEPT_EULA=1, or set eula=true in eula.txt."
        ));
    }

    let pin = load_version_pin(repo_root, &opts.version)?;
    let out_dir = &opts.out_dir;
    fs::create_dir_all(out_dir)
        .map_err(|e| format!("creating {}: {e}", out_dir.display()))?;

    let wanted_stamp = ExtractStamp {
        version: pin.id.clone(),
        server_jar_sha1: pin.server_jar_sha1.clone(),
        format: STAMP_FORMAT,
    };
    let stamp_path = out_dir.join(STAMP_FILE);
    if !opts.force
        && let Ok(text) = fs::read_to_string(&stamp_path)
        && let Ok(existing) = serde_json::from_str::<ExtractStamp>(&text)
        && existing == wanted_stamp
        && is_runtime_data_ready(out_dir)
    {
        println!(
            "Vanilla {} runtime assets at {} are already up to date (use --force to re-extract).",
            pin.id,
            out_dir.display()
        );
        check_via_mappings_hint(out_dir);
        if let Some(root) = repo_root
            && opts.legacy_crates_assets
        {
            sync_legacy_crates_assets(out_dir, root)?;
        }
        return Ok(());
    }

    // Choose cache directory: explicit --vanilla-dir, else reuse existing .vanilla if matching,
    // else gitignored .vanilla-cache/<id> (inside repo) or <out_dir>/.cache/<id> (standalone).
    let base_work = repo_root
        .map(Path::to_path_buf)
        .unwrap_or_else(|| out_dir.to_path_buf());
    let cache_dir = if let Some(ref d) = opts.cache_dir {
        if d.is_absolute() { d.clone() } else { base_work.join(d) }
    } else if let Some(root) = repo_root {
        let dot_vanilla = root.join(".vanilla");
        let existing_jar = dot_vanilla.join(format!("server-{}.jar", pin.id));
        if existing_jar.is_file() && sha1_file(&existing_jar).ok().as_deref() == Some(pin.server_jar_sha1.as_str()) {
            dot_vanilla
        } else {
            root.join(".vanilla-cache").join(&pin.id)
        }
    } else {
        out_dir.join(".cache").join(&pin.id)
    };
    fs::create_dir_all(&cache_dir)
        .map_err(|e| format!("creating {}: {e}", cache_dir.display()))?;

    let bundler_jar = cache_dir.join(format!("server-{}.jar", pin.id));
    if let Some(ref src_jar) = opts.jar {
        verify_sha1(src_jar, &pin.server_jar_sha1)?;
        if src_jar != &bundler_jar {
            fs::copy(src_jar, &bundler_jar).map_err(|e| format!("copy jar: {e}"))?;
        }
    } else if bundler_jar.is_file() {
        verify_sha1(&bundler_jar, &pin.server_jar_sha1)?;
    } else {
        if opts.no_download {
            return Err(format!(
                "official server jar not found at {} (--no-download set)",
                bundler_jar.display()
            ));
        }
        println!(
            "Downloading official Minecraft {} server JAR from Mojang...",
            pin.id
        );
        download_and_verify(&pin.server_jar_url, &bundler_jar, &pin.server_jar_sha1)?;
    }

    // Run Mojang's official data generator (also unbundles versions/<id>/server-<id>.jar + libraries/).
    // Strictly NO decompilation and NO Vineflower.
    let unbundled_jar = cache_dir
        .join("versions")
        .join(&pin.id)
        .join(format!("server-{}.jar", pin.id));
    let libs_dir = cache_dir.join("libraries");
    let generated_dir = cache_dir.join("generated");
    let reports_packets = generated_dir.join("reports").join("packets.json");
    let reports_commands = generated_dir.join("reports").join("commands.json");
    let cache_ok = unbundled_jar.is_file()
        && reports_packets.is_file()
        && reports_commands.is_file()
        && verify_unbundled_cache(&bundler_jar, &unbundled_jar, &libs_dir)?
        && verify_cache_integrity(&cache_dir, &pin.id, &pin.server_jar_sha1);
    if !cache_ok {
        for sub in ["versions", "libraries", "generated"] {
            let p = cache_dir.join(sub);
            if let Ok(meta) = fs::symlink_metadata(&p) {
                if meta.file_type().is_symlink() {
                    fs::remove_file(&p)
                        .map_err(|e| format!("removing symlink {}: {e}", p.display()))?;
                } else {
                    fs::remove_dir_all(&p)
                        .map_err(|e| format!("cleaning unverified cache {}: {e}", p.display()))?;
                }
            }
        }
        println!(
            "Running official Mojang data generator for {} (requires Java {})...",
            pin.id, pin.java_major
        );
        let mut gen_cmd = hidden_cmd(java_bin("java"));
        gen_cmd.current_dir(&cache_dir).args([
            "-Xmx2g",
            "-DbundlerMainClass=net.minecraft.data.Main",
            "-jar",
            &format!("server-{}.jar", pin.id),
            "--all",
            "--output",
            "generated",
        ]);
        run_cmd_checked(
            &mut gen_cmd,
            &format!(
                "Mojang data generator (requires Java {})",
                pin.java_major
            ),
        )?;
        write_cache_integrity(&cache_dir, &pin.id, &pin.server_jar_sha1)?;
    }

    if !verify_unbundled_cache(&bundler_jar, &unbundled_jar, &libs_dir)? {
        return Err(
            "extracted unbundled server/library JARs failed integrity verification against bundler JAR"
                .into(),
        );
    }

    let libs_dir = cache_dir.join("libraries");
    let jar_bytes = fs::read(&unbundled_jar)
        .map_err(|e| format!("reading {}: {e}", unbundled_jar.display()))?;
    let jar_entries = zip_reader::read_central_directory(&jar_bytes)?;

    println!("[1/7] Extracting data/...");
    extract_mc_data(
        repo_root,
        &cache_dir,
        out_dir,
        &unbundled_jar,
        &libs_dir,
        &generated_dir,
        &jar_bytes,
        &jar_entries,
    )?;
    fs::copy(out_dir.join("data/meta.json"), out_dir.join("meta.json"))
        .map_err(|e| format!("copy top-level meta.json: {e}"))?;

    println!("[2/7] Extracting loot/...");
    extract_mc_loot(repo_root, &cache_dir, out_dir, &unbundled_jar, &libs_dir, &generated_dir)?;

    println!("[3/7] Extracting advancements/...");
    extract_advancements(out_dir, &generated_dir)?;

    println!("[4/7] Extracting worldgen/...");
    extract_worldgen(out_dir, &jar_bytes, &jar_entries)?;

    println!("[5/7] Extracting world/...");
    extract_beichen_world(out_dir, &generated_dir)?;

    println!("[6/7] Extracting menu/...");
    extract_beichen_menu(out_dir, &generated_dir)?;

    println!("[7/7] Extracting player/entity_metadata.json...");
    extract_entity_metadata_fixture(out_dir)?;

    check_via_mappings_hint(out_dir);
    if let Some(root) = repo_root
        && opts.legacy_crates_assets
    {
        sync_legacy_crates_assets(out_dir, root)?;
    }

    let stamp_json = serde_json::to_string_pretty(&wanted_stamp)
        .map_err(|e| format!("serializing stamp: {e}"))?;
    fs::write(&stamp_path, format!("{stamp_json}\n"))
        .map_err(|e| format!("writing {}: {e}", stamp_path.display()))?;

    println!(
        "Done! Extracted Minecraft {} vanilla runtime assets to {} (EULA-compliant).",
        pin.id,
        out_dir.display()
    );
    Ok(())
}

fn check_via_mappings_hint(out_dir: &Path) {
    let via_dst = out_dir.join("via/mappings.bin.zlib");
    if !via_dst.is_file() {
        println!(
            "Note: optional multi-version Java 1.20–26.2 proxy tables (`{}`) are not generated.\n\
             Native MC 26.4.1 passthrough + Bedrock run without them; to generate 1.20–26.4 tables locally\n\
             under the Minecraft EULA, run:\n\
             \tpython3 tools/via-gen/gen_mappings.py --accept-eula --out {}",
            via_dst.display(),
            via_dst.display(),
        );
    }
}

fn sync_legacy_crates_assets(out_dir: &Path, root: &Path) -> Res<()> {
    for (src_rel, dst_rel) in [
        ("data", "crates/data/assets"),
        ("loot", "crates/loot/assets"),
        ("advancements", "crates/advancements/assets"),
        ("worldgen", "crates/worldgen/assets"),
        ("world", "crates/beichen-world/assets"),
        ("menu", "crates/beichen-menu/assets"),
        ("player", "crates/beichen-player/assets"),
    ] {
        replace_tree(&out_dir.join(src_rel), &root.join(dst_rel))?;
    }
    Ok(())
}

fn hidden_cmd(prog: impl AsRef<std::ffi::OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(prog);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn run_cmd_checked(cmd: &mut Command, label: &str) -> Res<()> {
    let output = cmd
        .output()
        .map_err(|e| format!("running {label}: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail_raw = if !stderr.trim().is_empty() {
        stderr.trim()
    } else {
        stdout.trim()
    };
    let detail: String = detail_raw
        .lines()
        .rev()
        .take(6)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join(" | ");
    if detail.is_empty() {
        Err(format!("{label} exited with {}", output.status))
    } else {
        let clipped: String = detail.chars().take(420).collect();
        Err(format!("{label} failed ({}): {clipped}", output.status))
    }
}

fn exe_name(tool: &str) -> String {
    if cfg!(windows) {
        format!("{tool}.exe")
    } else {
        tool.to_string()
    }
}

#[cfg(windows)]
fn scan_windows_jdk_dirs(tool_exe: &str) -> Option<PathBuf> {
    let mut roots = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Ok(base) = env::var(var)
            && !base.is_empty()
        {
            let b = PathBuf::from(base);
            for vendor in [
                "Eclipse Adoptium",
                "Java",
                "Microsoft",
                "Zulu",
                "Amazon Corretto",
                "BellSoft",
                "Semeru",
                "OpenJDK",
                "Temurin",
                "SapMachine",
                "GraalVM",
            ] {
                roots.push(b.join(vendor));
            }
        }
    }
    if let Ok(local) = env::var("LOCALAPPDATA")
        && !local.is_empty()
    {
        roots.push(PathBuf::from(&local).join("Programs").join("Eclipse Adoptium"));
        roots.push(PathBuf::from(&local).join("Programs").join("Java"));
    }

    let mut preferred: Vec<(u8, String, PathBuf)> = Vec::new();
    for vendor_dir in roots {
        let Ok(entries) = fs::read_dir(&vendor_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let bin = dir.join("bin").join(tool_exe);
            if !bin.is_file() {
                continue;
            }
            // Require javac alongside java so we pick a full JDK, not a JRE-only folder.
            if !dir.join("bin").join("javac.exe").is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let priority = if name.contains("26") {
                0
            } else if name.contains("25") {
                1
            } else {
                2
            };
            preferred.push((priority, name, bin));
        }
    }
    preferred.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
    preferred.into_iter().next().map(|(_, _, p)| p)
}

/// Locate a Java JDK binary (`java` / `javac`), preferring `JAVA_HOME`, then standard JDK 25+
/// install directories on Windows, then `PATH`.
pub fn find_jdk_bin(tool: &str) -> Option<PathBuf> {
    let fname = exe_name(tool);
    if let Ok(home) = env::var("JAVA_HOME")
        && !home.is_empty()
    {
        let candidate = PathBuf::from(&home).join("bin").join(&fname);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    #[cfg(windows)]
    if let Some(found) = scan_windows_jdk_dirs(&fname) {
        return Some(found);
    }
    if let Some(paths) = env::var_os("PATH") {
        for dir in env::split_paths(&paths) {
            let candidate = dir.join(&fname);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Returns `true` if both `java` and `javac` are discoverable on this machine.
pub fn has_jdk_compiler() -> bool {
    find_jdk_bin("java").is_some() && find_jdk_bin("javac").is_some()
}

fn java_bin(tool: &str) -> PathBuf {
    if let Some(found) = find_jdk_bin(tool) {
        return found;
    }
    if let Ok(home) = env::var("JAVA_HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home).join("bin").join(tool);
    }
    PathBuf::from(tool)
}

fn sha1_file(path: &Path) -> Res<String> {
    let bytes = fs::read(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    Ok(Sha1::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn verify_sha1(path: &Path, expected: &str) -> Res<()> {
    let got = sha1_file(path)?;
    if got == expected {
        Ok(())
    } else {
        Err(format!(
            "{}: SHA-1 mismatch (got {got}, expected {expected})",
            path.display()
        ))
    }
}

fn download_and_verify(url: &str, dest: &Path, sha1: &str) -> Res<()> {
    let part = PathBuf::from(format!("{}.part", dest.display()));
    let mut cmd = hidden_cmd("curl");
    cmd.args(["-fsSL", "-o"]).arg(&part).arg(url);
    if let Err(e) = run_cmd_checked(&mut cmd, &format!("curl {url}")) {
        let _ = fs::remove_file(&part);
        return Err(e);
    }
    if let Err(e) = verify_sha1(&part, sha1) {
        let _ = fs::remove_file(&part);
        return Err(e);
    }
    fs::rename(&part, dest).map_err(|e| format!("rename {}: {e}", part.display()))
}

fn build_java_classpath(server_jar: &Path, libs_dir: &Path) -> Res<String> {
    let mut jars = vec![server_jar.to_path_buf()];
    collect_files_with_ext(libs_dir, "jar", &mut jars)?;
    jars.sort();
    let sep = if cfg!(windows) { ";" } else { ":" };
    Ok(jars
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(sep))
}

fn collect_files_with_ext(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) -> Res<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| format!("reading {}: {e}", dir.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("dir entry in {}: {e}", dir.display()))?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let p = entry.path();
        let meta = fs::symlink_metadata(&p)
            .map_err(|e| format!("stat {}: {e}", p.display()))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_files_with_ext(&p, ext, out)?;
        } else if meta.is_file() && p.extension().and_then(|s| s.to_str()) == Some(ext) {
            out.push(p);
        }
    }
    Ok(())
}

fn replace_tree(src: &Path, dst: &Path) -> Res<usize> {
    if let Ok(meta) = fs::symlink_metadata(dst) {
        if meta.file_type().is_symlink() {
            return Err(format!("refusing to replace symlink destination {}", dst.display()));
        }
        fs::remove_dir_all(dst).map_err(|e| format!("removing {}: {e}", dst.display()))?;
    }
    copy_tree(src, dst)
}

fn copy_tree(src: &Path, dst: &Path) -> Res<usize> {
    if !src.is_dir() {
        return Err(format!("missing expected directory {}", src.display()));
    }
    fs::create_dir_all(dst).map_err(|e| format!("mkdir {}: {e}", dst.display()))?;
    let mut entries: Vec<_> = fs::read_dir(src)
        .map_err(|e| format!("read_dir {}: {e}", src.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("entry {}: {e}", src.display()))?;
    entries.sort_by_key(|e| e.file_name());
    let mut count = 0usize;
    for entry in entries {
        let s = entry.path();
        let meta = fs::symlink_metadata(&s)
            .map_err(|e| format!("stat {}: {e}", s.display()))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let d = dst.join(entry.file_name());
        if meta.is_dir() {
            count += copy_tree(&s, &d)?;
        } else if meta.is_file() {
            fs::copy(&s, &d)
                .map_err(|e| format!("copy {} -> {}: {e}", s.display(), d.display()))?;
            count += 1;
        }
    }
    Ok(count)
}

fn read_json(path: &Path) -> Res<Value> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("parse {}: {e}", path.display()))
}

// ---------------------------------------------------------------------------
// 1. crates/data/assets
// ---------------------------------------------------------------------------

fn extract_mc_data(
    repo_root: Option<&Path>,
    cache_dir: &Path,
    runtime_root: &Path,
    unbundled_jar: &Path,
    libs_dir: &Path,
    generated_dir: &Path,
    jar_bytes: &[u8],
    jar_entries: &[zip_reader::ZipEntry],
) -> Res<()> {
    let out_dir = runtime_root.join("data");
    fs::create_dir_all(&out_dir).map_err(|e| format!("mkdir {}: {e}", out_dir.display()))?;

    let classes_dir = cache_dir.join(".extractor-classes");
    fs::create_dir_all(&classes_dir)
        .map_err(|e| format!("mkdir {}: {e}", classes_dir.display()))?;
    let cp = build_java_classpath(unbundled_jar, libs_dir)?;
    let extractor_java =
        resolve_extractor_java(repo_root, cache_dir, "Extractor.java", EMBEDDED_EXTRACTOR_JAVA)?;
    let bootstrap_java = resolve_extractor_java(
        repo_root,
        cache_dir,
        "VanillaBootstrap.java",
        EMBEDDED_BOOTSTRAP_JAVA,
    )?;

    let mut javac_cmd = hidden_cmd(java_bin("javac"));
    javac_cmd
        .args(["-proc:none", "-nowarn", "-d"])
        .arg(&classes_dir)
        .arg("-cp")
        .arg(&cp)
        .arg(&extractor_java)
        .arg(&bootstrap_java);
    run_cmd_checked(&mut javac_cmd, "javac Extractor.java (requires JDK 25)")?;

    let sep = if cfg!(windows) { ";" } else { ":" };
    let run_cp = format!("{cp}{sep}{}", classes_dir.display());
    let mut java_cmd = hidden_cmd(java_bin("java"));
    java_cmd
        .args(["-Xmx2g", "-Duser.timezone=UTC", "-cp", &run_cp, "Extractor"])
        .arg(&out_dir);
    run_cmd_checked(&mut java_cmd, "java Extractor")?;

    // Copy vanilla reports: registries.json, packets.json
    let reports = generated_dir.join("reports");
    for name in ["registries.json", "packets.json"] {
        fs::copy(reports.join(name), out_dir.join(name))
            .map_err(|e| format!("copy report {name}: {e}"))?;
    }

    // Extract en_us.json + apply deprecated.json directly from unbundled server JAR
    let lang_entry = zip_reader::find_entry(jar_entries, "assets/minecraft/lang/en_us.json")
        .ok_or("missing assets/minecraft/lang/en_us.json in server JAR")?;
    let mut lang_map: BTreeMap<String, String> =
        serde_json::from_slice(&zip_reader::read_entry(jar_bytes, lang_entry)?)
            .map_err(|e| format!("parse en_us.json: {e}"))?;
    if let Some(dep_entry) =
        zip_reader::find_entry(jar_entries, "assets/minecraft/lang/deprecated.json")
    {
        #[derive(Deserialize)]
        struct Deprecated {
            #[serde(default)]
            removed: Vec<String>,
            #[serde(default)]
            renamed: BTreeMap<String, String>,
        }
        let dep: Deprecated =
            serde_json::from_slice(&zip_reader::read_entry(jar_bytes, dep_entry)?)
                .map_err(|e| format!("parse deprecated.json: {e}"))?;
        for k in dep.removed {
            lang_map.remove(&k);
        }
        for (from, to) in dep.renamed {
            match lang_map.remove(&from) {
                Some(v) => {
                    lang_map.insert(to, v);
                }
                None => {
                    lang_map.remove(&to);
                }
            }
        }
    }
    let lang_json = serde_json::to_string(&lang_map).map_err(|e| format!("encode en_us: {e}"))?;
    fs::write(out_dir.join("en_us.json"), format!("{lang_json}\n"))
        .map_err(|e| format!("write en_us.json: {e}"))?;

    // command_roots.txt from generated/reports/commands.json
    let cmds = read_json(&reports.join("commands.json"))?;
    let mut roots: Vec<String> = cmds
        .get("children")
        .and_then(Value::as_object)
        .ok_or("commands.json missing children")?
        .keys()
        .cloned()
        .collect();
    roots.sort();
    fs::write(out_dir.join("command_roots.txt"), roots.join("\n") + "\n")
        .map_err(|e| format!("write command_roots.txt: {e}"))?;

    // datapack_ids/*.txt
    let mc_data = generated_dir.join("data/minecraft");
    let dp_dir = out_dir.join("datapack_ids");
    fs::create_dir_all(&dp_dir).map_err(|e| format!("mkdir {}: {e}", dp_dir.display()))?;
    for (sub, stem) in [
        ("loot_table", "loot_table"),
        ("predicate", "predicate"),
        ("dialog", "dialog"),
        ("worldgen/template_pool", "worldgen_template_pool"),
        ("worldgen/feature", "worldgen_feature"),
    ] {
        let base = mc_data.join(sub);
        let mut files = Vec::new();
        collect_files_with_ext(&base, "json", &mut files)?;
        let mut ids: Vec<String> = files
            .into_iter()
            .filter_map(|p| {
                let rel = p.strip_prefix(&base).ok()?;
                let s = rel.to_string_lossy().replace('\\', "/");
                let stem_id = s.strip_suffix(".json")?;
                Some(format!("minecraft:{stem_id}"))
            })
            .collect();
        ids.sort();
        fs::write(dp_dir.join(format!("{stem}.txt")), ids.join("\n") + "\n")
            .map_err(|e| format!("write datapack_ids/{stem}.txt: {e}"))?;
    }

    // datapack_ids/recipe.txt: learnable non-special recipes
    let recipe_base = mc_data.join("recipe");
    let mut recipe_files = Vec::new();
    collect_files_with_ext(&recipe_base, "json", &mut recipe_files)?;
    let mut learnable: Vec<String> = Vec::new();
    for p in recipe_files {
        let j = read_json(&p)?;
        let ty = j.get("type").and_then(Value::as_str).unwrap_or("");
        if ty == "minecraft:brewing"
            || ty == "minecraft:crafting_decorated_pot"
            || ty.starts_with("minecraft:crafting_special_")
        {
            continue;
        }
        let rel = p
            .strip_prefix(&recipe_base)
            .map_err(|e| format!("strip prefix: {e}"))?;
        let s = rel.to_string_lossy().replace('\\', "/");
        if let Some(stem_id) = s.strip_suffix(".json") {
            learnable.push(format!("minecraft:{stem_id}"));
        }
    }
    learnable.sort();
    fs::write(dp_dir.join("recipe.txt"), learnable.join("\n") + "\n")
        .map_err(|e| format!("write datapack_ids/recipe.txt: {e}"))?;

    // block_transformer/{axe,hoe,shovel}.json
    replace_tree(
        &mc_data.join("block_transformer"),
        &out_dir.join("block_transformer"),
    )?;

    Ok(())
}

// ---------------------------------------------------------------------------
// 2. crates/loot/assets
// ---------------------------------------------------------------------------

fn extract_mc_loot(
    repo_root: Option<&Path>,
    cache_dir: &Path,
    runtime_root: &Path,
    unbundled_jar: &Path,
    libs_dir: &Path,
    generated_dir: &Path,
) -> Res<()> {
    let mc_gen = generated_dir.join("data/minecraft");
    let data_root = generated_dir.join("data");
    let out = runtime_root.join("loot");
    fs::create_dir_all(&out).map_err(|e| format!("mkdir {}: {e}", out.display()))?;

    for (src_rel, dst_rel) in [
        ("loot_table/archaeology", "archaeology"),
        ("loot_table/barrels", "barrels"),
        ("loot_table/blocks", "blocks"),
        ("loot_table/brush", "brush"),
        ("loot_table/carve", "carve"),
        ("loot_table/charged_creeper", "charged_creeper"),
        ("loot_table/chests", "chests"),
        ("loot_table/dispensers", "dispensers"),
        ("loot_table/entities", "entities"),
        ("loot_table/equipment", "equipment"),
        ("loot_table/pots", "pots"),
        ("loot_table/shearing", "shearing"),
        ("loot_table/spawners", "spawners"),
        ("loot_table/till", "till"),
        ("villager_trade", "trades"),
        ("trade_set", "trade_sets"),
        ("tags/villager_trade", "trade_tags"),
        ("enchantment_provider", "enchantment_provider"),
        ("predicate", "predicate"),
        ("context_int_provider", "context_int_provider"),
        ("context_float_provider", "context_float_provider"),
    ] {
        replace_tree(&mc_gen.join(src_rel), &out.join(dst_rel))?;
    }

    // Gameplay subset
    let gp_src = mc_gen.join("loot_table/gameplay");
    let gp_dst = out.join("gameplay");
    if gp_dst.exists() {
        fs::remove_dir_all(&gp_dst).map_err(|e| format!("rm gameplay: {e}"))?;
    }
    fs::create_dir_all(&gp_dst).map_err(|e| format!("mkdir gameplay: {e}"))?;
    for rel in [
        "fishing.json",
        "fishing",
        "piglin_bartering.json",
        "sniffer_digging.json",
        "cat_morning_gift.json",
        "hero_of_the_village",
        "armadillo_shed.json",
        "chicken_lay.json",
        "panda_sneeze.json",
        "turtle_grow.json",
    ] {
        let s = gp_src.join(rel);
        let d = gp_dst.join(rel);
        if s.is_dir() {
            copy_tree(&s, &d)?;
        } else if s.is_file() {
            fs::copy(&s, &d).map_err(|e| format!("copy {}: {e}", s.display()))?;
        } else {
            return Err(format!("missing expected gameplay loot table {}", s.display()));
        }
    }

    // Harvest subset
    let hv_src = mc_gen.join("loot_table/harvest");
    let hv_dst = out.join("harvest");
    if hv_dst.exists() {
        fs::remove_dir_all(&hv_dst).map_err(|e| format!("rm harvest: {e}"))?;
    }
    fs::create_dir_all(&hv_dst).map_err(|e| format!("mkdir harvest: {e}"))?;
    for rel in ["beehive.json", "cave_vine.json", "sweet_berry_bush.json"] {
        let s = hv_src.join(rel);
        fs::copy(&s, hv_dst.join(rel))
            .map_err(|e| format!("copy {}: {e}", s.display()))?;
    }

    // smelting.json (expand #item tags recursively)
    let mut recipe_files = Vec::new();
    let recipe_dir = mc_gen.join("recipe");
    for entry in fs::read_dir(&recipe_dir).map_err(|e| format!("read_dir recipe: {e}"))? {
        let p = entry.map_err(|e| format!("recipe entry: {e}"))?.path();
        if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("json") {
            recipe_files.push(p);
        }
    }
    recipe_files.sort();
    let mut smelt: BTreeMap<String, String> = BTreeMap::new();
    for p in recipe_files {
        let j = read_json(&p)?;
        let ty = j.get("type").and_then(Value::as_str).unwrap_or("");
        if ty != "minecraft:smelting" && ty != "smelting" {
            continue;
        }
        let res_val = j.get("result").ok_or_else(|| format!("{}: missing result", p.display()))?;
        let result_id = match res_val {
            Value::String(s) => s.clone(),
            Value::Object(m) => {
                if let Some(c) = m.get("count").and_then(Value::as_u64)
                    && c != 1
                {
                    return Err(format!("{}: smelting count {c} != 1", p.display()));
                }
                m.get("id")
                    .or_else(|| m.get("item"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("{}: missing result id", p.display()))?
                    .to_owned()
            }
            _ => return Err(format!("{}: unexpected result shape", p.display())),
        };
        let ing = j
            .get("ingredient")
            .ok_or_else(|| format!("{}: missing ingredient", p.display()))?;
        for item in expand_ingredient_items(&data_root, ing)? {
            if let Some(prev) = smelt.get(&item)
                && prev != &result_id
            {
                return Err(format!(
                    "{}: {item} already smelts to {prev}, not {result_id}",
                    p.display()
                ));
            }
            smelt.insert(item, result_id.clone());
        }
    }
    let mut smelt_out = String::from("{\n");
    let total = smelt.len();
    for (idx, (k, v)) in smelt.into_iter().enumerate() {
        let ks = serde_json::to_string(&k).unwrap();
        let vs = serde_json::to_string(&v).unwrap();
        let comma = if idx + 1 < total { "," } else { "" };
        smelt_out.push_str(&format!("{ks}: {vs}{comma}\n"));
    }
    smelt_out.push_str("}\n");
    fs::write(out.join("smelting.json"), smelt_out)
        .map_err(|e| format!("write smelting.json: {e}"))?;

    // requires_correct_tool.txt via RequiresCorrectToolDump.java
    let classes_dir = cache_dir.join(".extractor-classes");
    fs::create_dir_all(&classes_dir)
        .map_err(|e| format!("mkdir {}: {e}", classes_dir.display()))?;
    let cp = build_java_classpath(unbundled_jar, libs_dir)?;
    let tool_java = resolve_extractor_java(
        repo_root,
        cache_dir,
        "RequiresCorrectToolDump.java",
        EMBEDDED_TOOL_DUMP_JAVA,
    )?;
    let mut javac_cmd = hidden_cmd(java_bin("javac"));
    javac_cmd
        .args(["-proc:none", "-nowarn", "-d"])
        .arg(&classes_dir)
        .arg("-cp")
        .arg(&cp)
        .arg(&tool_java);
    run_cmd_checked(
        &mut javac_cmd,
        "javac RequiresCorrectToolDump.java (requires JDK 25)",
    )?;
    let sep = if cfg!(windows) { ";" } else { ":" };
    let run_cp = format!("{cp}{sep}{}", classes_dir.display());
    let tool_txt = out.join("requires_correct_tool.txt");
    let mut java_cmd = hidden_cmd(java_bin("java"));
    java_cmd
        .args(["-cp", &run_cp, "RequiresCorrectToolDump"])
        .arg(&tool_txt);
    run_cmd_checked(&mut java_cmd, "java RequiresCorrectToolDump")?;
    Ok(())
}

fn expand_item_tag(data_root: &Path, tag: &str, seen: &mut BTreeSet<String>) -> Res<Vec<String>> {
    if !seen.insert(tag.to_owned()) {
        return Ok(Vec::new());
    }
    let (ns, name) = tag.split_once(':').unwrap_or(("minecraft", tag));
    let f = data_root.join(ns).join("tags/item").join(format!("{name}.json"));
    let j = read_json(&f)?;
    let vals = j
        .get("values")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{}: missing values", f.display()))?;
    let mut out = Vec::new();
    for v in vals {
        let id = match v {
            Value::String(s) => s.as_str(),
            Value::Object(m) => m.get("id").and_then(Value::as_str).unwrap_or(""),
            _ => "",
        };
        if let Some(sub) = id.strip_prefix('#') {
            out.extend(expand_item_tag(data_root, sub, seen)?);
        } else if !id.is_empty() {
            out.push(id.to_owned());
        }
    }
    Ok(out)
}

fn expand_ingredient_items(data_root: &Path, ing: &Value) -> Res<Vec<String>> {
    match ing {
        Value::String(s) => {
            if let Some(tag) = s.strip_prefix('#') {
                expand_item_tag(data_root, tag, &mut BTreeSet::new())
            } else {
                Ok(vec![s.clone()])
            }
        }
        Value::Array(arr) => {
            let mut out = Vec::new();
            for item in arr {
                out.extend(expand_ingredient_items(data_root, item)?);
            }
            Ok(out)
        }
        Value::Object(m) => {
            if let Some(item) = m.get("item").and_then(Value::as_str) {
                Ok(vec![item.to_owned()])
            } else if let Some(tag) = m.get("tag").and_then(Value::as_str) {
                expand_item_tag(data_root, tag, &mut BTreeSet::new())
            } else {
                Err(format!("unhandled ingredient object: {ing}"))
            }
        }
        _ => Err(format!("unhandled ingredient: {ing}")),
    }
}

// ---------------------------------------------------------------------------
// 3. crates/advancements/assets
// ---------------------------------------------------------------------------

fn extract_advancements(runtime_root: &Path, generated_dir: &Path) -> Res<()> {
    replace_tree(
        &generated_dir.join("data/minecraft/advancement"),
        &runtime_root.join("advancements/advancement"),
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 4. worldgen/
// ---------------------------------------------------------------------------

fn extract_worldgen(
    runtime_root: &Path,
    jar_bytes: &[u8],
    jar_entries: &[zip_reader::ZipEntry],
) -> Res<()> {
    let base = runtime_root.join("worldgen");
    if base.exists() {
        fs::remove_dir_all(&base).map_err(|e| format!("rm {}: {e}", base.display()))?;
    }
    fs::create_dir_all(&base).map_err(|e| format!("mkdir {}: {e}", base.display()))?;

    let mut normal_preset_bytes: Option<Vec<u8>> = None;
    for entry in jar_entries {
        let rel_out = if let Some(rel) = entry.name.strip_prefix("data/minecraft/structure/") {
            if !rel.ends_with(".nbt") {
                continue;
            }
            PathBuf::from("structure").join(validate_safe_rel_path(rel)?)
        } else if let Some(rel) = entry.name.strip_prefix("data/minecraft/worldgen/") {
            if !rel.ends_with(".json") {
                continue;
            }
            let kind = rel.split('/').next().unwrap_or("");
            if !WORLDGEN_JSON_KINDS.contains(&kind) {
                continue;
            }
            PathBuf::from("worldgen").join(validate_safe_rel_path(rel)?)
        } else if let Some(rel) = entry.name.strip_prefix("data/minecraft/tags/worldgen/") {
            if !rel.ends_with(".json") {
                continue;
            }
            PathBuf::from("tags/worldgen").join(validate_safe_rel_path(rel)?)
        } else {
            continue;
        };

        let bytes = zip_reader::read_entry(jar_bytes, entry)?;
        if entry.name == "data/minecraft/worldgen/world_preset/normal.json" {
            normal_preset_bytes = Some(bytes.clone());
        }
        let dst = base.join(rel_out);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        fs::write(&dst, &bytes).map_err(|e| format!("write {}: {e}", dst.display()))?;
    }

    // Slice dimension/{overworld,the_nether,the_end}.json from world_preset/normal.json
    let preset_raw = normal_preset_bytes
        .ok_or("missing data/minecraft/worldgen/world_preset/normal.json in server JAR")?;
    let preset: Value = serde_json::from_slice(&preset_raw)
        .map_err(|e| format!("parse world_preset/normal.json: {e}"))?;
    let dims = preset
        .get("dimensions")
        .and_then(Value::as_object)
        .ok_or("world_preset/normal.json missing dimensions")?;
    let dim_dir = base.join("dimension");
    fs::create_dir_all(&dim_dir).map_err(|e| format!("mkdir dimension: {e}"))?;
    for id in DIMENSIONS {
        let stem = id.strip_prefix("minecraft:").unwrap_or(id);
        let doc = dims
            .get(id)
            .ok_or_else(|| format!("world_preset/normal.json missing {id}"))?;
        let pretty = serde_json::to_string_pretty(doc)
            .map_err(|e| format!("serialize dimension {id}: {e}"))?;
        fs::write(dim_dir.join(format!("{stem}.json")), format!("{pretty}\n"))
            .map_err(|e| format!("write dimension/{stem}.json: {e}"))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 5. crates/beichen-world/assets
// ---------------------------------------------------------------------------

fn extract_beichen_world(runtime_root: &Path, generated_dir: &Path) -> Res<()> {
    let mc = generated_dir.join("data/minecraft");
    let out = runtime_root.join("world");
    fs::create_dir_all(&out).map_err(|e| format!("mkdir {}: {e}", out.display()))?;

    // trial_spawner/**
    replace_tree(&mc.join("trial_spawner"), &out.join("trial_spawner"))?;

    // dimension_types.json
    let mut dt_map = Map::new();
    let mut dt_files = Vec::new();
    collect_files_with_ext(&mc.join("dimension_type"), "json", &mut dt_files)?;
    for p in dt_files {
        let stem = p
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or("bad dimension_type filename")?;
        let mut j = read_json(&p)?;
        if let Some(attrs) = j.get_mut("attributes").and_then(Value::as_object_mut) {
            attrs.retain(|k, _| k.starts_with("minecraft:gameplay/"));
        }
        dt_map.insert(format!("minecraft:{stem}"), j);
    }
    fs::write(
        out.join("dimension_types.json"),
        serde_json::to_string(&Value::Object(dt_map)).unwrap() + "\n",
    )
    .map_err(|e| format!("write dimension_types.json: {e}"))?;

    // biome_attributes.json
    let mut ba_map = Map::new();
    let mut bio_files = Vec::new();
    collect_files_with_ext(&mc.join("worldgen/biome"), "json", &mut bio_files)?;
    for p in bio_files {
        let stem = p
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or("bad biome filename")?;
        let j = read_json(&p)?;
        if let Some(attrs) = j.get("attributes").and_then(Value::as_object) {
            let mut filtered = Map::new();
            for (k, v) in attrs {
                if BIOME_GAMEPLAY_KEYS.contains(&k.as_str()) {
                    filtered.insert(k.clone(), v.clone());
                }
            }
            if !filtered.is_empty() {
                ba_map.insert(format!("minecraft:{stem}"), Value::Object(filtered));
            }
        }
    }
    fs::write(
        out.join("biome_attributes.json"),
        serde_json::to_string(&Value::Object(ba_map)).unwrap() + "\n",
    )
    .map_err(|e| format!("write biome_attributes.json: {e}"))?;

    // timelines.json
    let mut tl_map = Map::new();
    let mut tl_files = Vec::new();
    collect_files_with_ext(&mc.join("timeline"), "json", &mut tl_files)?;
    for p in tl_files {
        let stem = p
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or("bad timeline filename")?;
        let j = read_json(&p)?;
        let Some(raw_tracks) = j.get("tracks").and_then(Value::as_object) else {
            continue;
        };
        let mut tracks = Map::new();
        for (tk, tv) in raw_tracks {
            if tk.starts_with("minecraft:gameplay/")
                || tk == "minecraft:visual/sun_angle"
                || tk == "minecraft:visual/moon_phase"
            {
                let mut val = tv.clone();
                if tk == "minecraft:visual/moon_phase"
                    && let Some(obj) = val.as_object_mut()
                {
                    obj.entry("ease".to_owned())
                        .or_insert_with(|| Value::String("constant".to_owned()));
                }
                tracks.insert(tk.clone(), val);
            }
        }
        if !tracks.is_empty() {
            let mut entry = Map::new();
            if let Some(clock) = j.get("clock") {
                entry.insert("clock".to_owned(), clock.clone());
            }
            if let Some(pt) = j.get("period_ticks") {
                entry.insert("period_ticks".to_owned(), pt.clone());
            }
            entry.insert("tracks".to_owned(), Value::Object(tracks));
            tl_map.insert(format!("minecraft:{stem}"), Value::Object(entry));
        }
    }
    fs::write(
        out.join("timelines.json"),
        serde_json::to_string(&Value::Object(tl_map)).unwrap() + "\n",
    )
    .map_err(|e| format!("write timelines.json: {e}"))?;

    Ok(())
}

// ---------------------------------------------------------------------------
// 6. crates/beichen-menu/assets
// ---------------------------------------------------------------------------

fn extract_beichen_menu(runtime_root: &Path, generated_dir: &Path) -> Res<()> {
    let mc = generated_dir.join("data/minecraft");
    let out = runtime_root.join("menu");
    fs::create_dir_all(&out).map_err(|e| format!("mkdir {}: {e}", out.display()))?;

    // recipes.json, stonecutting.json, brewing.json
    let recipe_dir = mc.join("recipe");
    let mut recipe_files = Vec::new();
    collect_files_with_ext(&recipe_dir, "json", &mut recipe_files)?;

    let mut recipes: Vec<(String, Value)> = Vec::new();
    let mut stonecutting: Vec<(String, Value)> = Vec::new();
    let mut brewing: Vec<(String, Value)> = Vec::new();
    let mut cooking: Vec<(String, Value)> = Vec::new();

    for p in recipe_files {
        let rel = p
            .strip_prefix(&recipe_dir)
            .map_err(|e| format!("strip recipe prefix: {e}"))?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        let id = format!(
            "minecraft:{}",
            rel_str.strip_suffix(".json").unwrap_or(&rel_str)
        );
        let j = read_json(&p)?;
        let ty = j.get("type").and_then(Value::as_str).unwrap_or("");
        if ty == "minecraft:brewing" {
            let mut obj = j.as_object().cloned().unwrap_or_default();
            obj.insert("_id".into(), Value::String(id.clone()));
            brewing.push((id, Value::Object(obj)));
        } else if ty == "minecraft:stonecutting" {
            let mut obj = Map::new();
            if let Some(ing) = j.get("ingredient") {
                obj.insert("ingredient".into(), ing.clone());
            }
            if let Some(res) = j.get("result") {
                obj.insert("result".into(), res.clone());
            }
            obj.insert("_id".into(), Value::String(id.clone()));
            stonecutting.push((id, Value::Object(obj)));
        } else if ty.starts_with("minecraft:crafting_") || ty.starts_with("minecraft:smithing_") {
            let mut obj = j.as_object().cloned().unwrap_or_default();
            obj.insert("_id".into(), Value::String(id.clone()));
            recipes.push((id, Value::Object(obj)));
        } else if matches!(
            ty,
            "minecraft:smelting"
                | "minecraft:blasting"
                | "minecraft:smoking"
                | "minecraft:campfire_cooking"
        ) && p.parent() == Some(recipe_dir.as_path())
        {
            let mut obj = Map::new();
            obj.insert("type".into(), Value::String(ty.to_owned()));
            if let Some(v) = j.get("cookingtime") {
                obj.insert("cookingtime".into(), v.clone());
            }
            if let Some(v) = j.get("experience") {
                obj.insert("experience".into(), v.clone());
            }
            if let Some(v) = j.get("ingredient") {
                obj.insert("ingredient".into(), v.clone());
            }
            if let Some(v) = j.get("result") {
                obj.insert("result".into(), v.clone());
            }
            obj.insert(
                "category".into(),
                Value::String(
                    j.get("category")
                        .and_then(Value::as_str)
                        .unwrap_or("misc")
                        .to_owned(),
                ),
            );
            obj.insert(
                "group".into(),
                Value::String(
                    j.get("group")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                ),
            );
            obj.insert("_id".into(), Value::String(id.clone()));
            cooking.push((id, Value::Object(obj)));
        }
    }

    recipes.sort_by(|a, b| a.0.cmp(&b.0));
    stonecutting.sort_by(|a, b| a.0.cmp(&b.0));
    brewing.sort_by(|a, b| a.0.cmp(&b.0));
    cooking.sort_by(|a, b| a.0.cmp(&b.0));

    let only_vals = |v: Vec<(String, Value)>| Value::Array(v.into_iter().map(|(_, x)| x).collect());
    fs::write(
        out.join("recipes.json"),
        serde_json::to_string(&only_vals(recipes)).unwrap() + "\n",
    )
    .map_err(|e| format!("write recipes.json: {e}"))?;
    fs::write(
        out.join("stonecutting.json"),
        serde_json::to_string(&only_vals(stonecutting)).unwrap(),
    )
    .map_err(|e| format!("write stonecutting.json: {e}"))?;
    fs::write(
        out.join("brewing.json"),
        serde_json::to_string(&only_vals(brewing)).unwrap() + "\n",
    )
    .map_err(|e| format!("write brewing.json: {e}"))?;
    fs::write(
        out.join("cooking.json"),
        serde_json::to_string(&only_vals(cooking)).unwrap(),
    )
    .map_err(|e| format!("write cooking.json: {e}"))?;

    // fuel.json
    let fast_pred = read_json(&mc.join("predicate/block/fast_cooking.json"))?;
    if fast_pred.get("type").and_then(Value::as_str) != Some("minecraft:match_block") {
        return Err("predicate/block/fast_cooking.json has unexpected type".into());
    }
    let item_reports_dir = generated_dir.join("reports/minecraft/components/item");
    let mut item_report_files = Vec::new();
    collect_files_with_ext(&item_reports_dir, "json", &mut item_report_files)?;
    let mut fuel_rows = Vec::new();
    for p in item_report_files {
        let stem = p
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or("bad item component report name")?;
        let report = read_json(&p)?;
        let Some(cf) = report
            .get("components")
            .and_then(|c| c.get("minecraft:cooking_fuel"))
        else {
            continue;
        };
        let burn_node = cf.get("burn_time").ok_or("cooking_fuel missing burn_time")?;
        let speed_node = cf
            .get("speed_multiplier")
            .ok_or("cooking_fuel missing speed_multiplier")?;
        let burn_time = eval_context_provider(&mc, "context_int_provider", burn_node, false, true)? as i64;
        let fast_burn_time = eval_context_provider(&mc, "context_int_provider", burn_node, true, true)? as i64;
        let speed_multiplier =
            eval_context_provider(&mc, "context_float_provider", speed_node, false, false)?;
        let fast_speed_multiplier =
            eval_context_provider(&mc, "context_float_provider", speed_node, true, false)?;

        let mut row = Map::new();
        row.insert("item".into(), Value::String(format!("minecraft:{stem}")));
        row.insert("burn_time".into(), Value::from(burn_time));
        row.insert("fast_burn_time".into(), Value::from(fast_burn_time));
        row.insert("speed_multiplier".into(), Value::from(speed_multiplier));
        row.insert(
            "fast_speed_multiplier".into(),
            Value::from(fast_speed_multiplier),
        );
        fuel_rows.push(Value::Object(row));
    }
    let mut fuel_doc = Map::new();
    fuel_doc.insert(
        "fast_cooking_blocks".into(),
        fast_pred.get("blocks").cloned().unwrap_or(Value::Null),
    );
    fuel_doc.insert("fuel".into(), Value::Array(fuel_rows));
    fs::write(
        out.join("fuel.json"),
        serde_json::to_string(&Value::Object(fuel_doc)).unwrap(),
    )
    .map_err(|e| format!("write fuel.json: {e}"))?;

    // enchant_tags.json
    let ench_dir = mc.join("tags/enchantment");
    let mut ench_files = Vec::new();
    collect_files_with_ext(&ench_dir, "json", &mut ench_files)?;
    let mut raw_tags: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for p in ench_files {
        let rel = p
            .strip_prefix(&ench_dir)
            .map_err(|e| format!("strip ench tag prefix: {e}"))?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        let tag_key = rel_str
            .strip_suffix(".json")
            .unwrap_or(&rel_str)
            .to_owned();
        let j = read_json(&p)?;
        let vals = j
            .get("values")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut items = Vec::new();
        for v in vals {
            match v {
                Value::String(s) => items.push(s),
                Value::Object(m) => {
                    if let Some(id) = m.get("id").and_then(Value::as_str) {
                        items.push(id.to_owned());
                    }
                }
                _ => {}
            }
        }
        raw_tags.insert(tag_key, items);
    }
    let mut resolved_tags: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for key in raw_tags.keys() {
        resolved_tags.insert(
            key.clone(),
            resolve_enchant_tag(&raw_tags, key, &mut BTreeSet::new()),
        );
    }
    fs::write(
        out.join("enchant_tags.json"),
        serde_json::to_string(&resolved_tags).unwrap() + "\n",
    )
    .map_err(|e| format!("write enchant_tags.json: {e}"))?;

    Ok(())
}

const MAX_CONTEXT_PROVIDER_DEPTH: usize = 32;

fn eval_context_provider(
    mc: &Path,
    kind: &str,
    node: &Value,
    fast: bool,
    is_int: bool,
) -> Res<f64> {
    eval_context_provider_depth(mc, kind, node, fast, is_int, 0)
}

fn eval_context_provider_depth(
    mc: &Path,
    kind: &str,
    node: &Value,
    fast: bool,
    is_int: bool,
    depth: usize,
) -> Res<f64> {
    if depth >= MAX_CONTEXT_PROVIDER_DEPTH {
        return Err("context provider recursion depth exceeded".into());
    }
    if let Some(n) = node.as_f64() {
        return Ok(n);
    }
    if let Some(s) = node.as_str() {
        let rel = s
            .strip_prefix("minecraft:")
            .ok_or_else(|| format!("unsupported context provider ref {s}"))?;
        let safe_rel = validate_safe_rel_path(&format!("{rel}.json"))?;
        let doc = read_json(&mc.join(kind).join(safe_rel))?;
        return eval_context_provider_depth(mc, kind, &doc, fast, is_int, depth + 1);
    }
    let ty = node.get("type").and_then(Value::as_str).unwrap_or("");
    match ty {
        "minecraft:conditional" => {
            let cond = node.get("condition").and_then(Value::as_str).unwrap_or("");
            if cond != "minecraft:block/fast_cooking" {
                return Err(format!("unsupported fuel condition {cond}"));
            }
            let branch = if fast {
                node.get("on_true")
            } else {
                node.get("on_false")
            }
            .ok_or("conditional provider missing branch")?;
            eval_context_provider_depth(mc, kind, branch, fast, is_int, depth + 1)
        }
        "minecraft:div" => {
            let l = eval_context_provider_depth(
                mc,
                kind,
                node.get("left").ok_or("div missing left")?,
                fast,
                is_int,
                depth + 1,
            )?;
            let r = eval_context_provider_depth(
                mc,
                kind,
                node.get("right").ok_or("div missing right")?,
                fast,
                is_int,
                depth + 1,
            )?;
            Ok(if is_int { (l / r).trunc() } else { l / r })
        }
        _ => Err(format!("unsupported context provider node: {node}")),
    }
}

fn resolve_enchant_tag(
    raw: &BTreeMap<String, Vec<String>>,
    key: &str,
    seen: &mut BTreeSet<String>,
) -> Vec<String> {
    if !seen.insert(key.to_owned()) {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Some(items) = raw.get(key) {
        for item in items {
            if let Some(sub) = item.strip_prefix("#minecraft:") {
                let mut sub_seen = seen.clone();
                for x in resolve_enchant_tag(raw, sub, &mut sub_seen) {
                    if !out.contains(&x) {
                        out.push(x);
                    }
                }
            } else if !out.contains(item) {
                out.push(item.clone());
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 7. crates/beichen-player/assets/entity_metadata.json
// ---------------------------------------------------------------------------

fn extract_entity_metadata_fixture(runtime_root: &Path) -> Res<()> {
    let src = runtime_root.join("data/entity_data.json");
    let dst_dir = runtime_root.join("player");
    fs::create_dir_all(&dst_dir).map_err(|e| format!("mkdir {}: {e}", dst_dir.display()))?;

    let data = read_json(&src)?;
    let accessors = data
        .get("accessors")
        .and_then(Value::as_object)
        .ok_or("entity_data.json missing accessors")?;
    let types = data
        .get("types")
        .and_then(Value::as_object)
        .ok_or("entity_data.json missing types")?;

    let mut fixture: BTreeMap<String, Vec<[i64; 2]>> = BTreeMap::new();
    for (name, chain_val) in types {
        let chain = chain_val
            .as_array()
            .ok_or_else(|| format!("entity_data.json: {name} chain not array"))?;
        let mut rows: Vec<[i64; 2]> = Vec::new();
        for cls_v in chain {
            let cls = cls_v.as_str().ok_or("class name not string")?;
            let recs = accessors
                .get(cls)
                .and_then(Value::as_array)
                .ok_or_else(|| format!("entity_data.json: missing accessors for {cls}"))?;
            for r in recs {
                let id = r.get("id").and_then(Value::as_i64).ok_or("missing accessor id")?;
                let ser = r
                    .get("serializer")
                    .and_then(Value::as_i64)
                    .ok_or("missing serializer")?;
                rows.push([id, ser]);
            }
        }
        rows.sort_by_key(|r| r[0]);
        for w in rows.windows(2) {
            if w[0][0] == w[1][0] {
                return Err(format!("{name}: duplicate accessor id {}", w[0][0]));
            }
        }
        fixture.insert(name.clone(), rows);
    }

    let json = serde_json::to_string(&fixture).map_err(|e| format!("encode entity_metadata: {e}"))?;
    fs::write(dst_dir.join("entity_metadata.json"), json)
        .map_err(|e| format!("write entity_metadata.json: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eula_file_parsing_requires_explicit_true() {
        let dir = env::temp_dir().join(format!("beichen-eula-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        fs::write(dir.join("eula.txt"), "# comment\neula=false\n").unwrap();
        assert!(!is_eula_accepted(&dir, false));

        fs::write(dir.join("eula.txt"), "# comment\nEULA = TRUE\n").unwrap();
        assert!(is_eula_accepted(&dir, false));

        assert!(is_eula_accepted(&dir, true));
        let _ = fs::remove_dir_all(&dir);
    }
}

const CACHE_INTEGRITY_FILE: &str = ".vanilla-cache-integrity.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct CacheIntegrityManifest {
    version: String,
    bundler_sha1: String,
    files: BTreeMap<String, String>,
}

/// Validate a ZIP entry or resource relative path so extraction can never escape `base` (Zip Slip).
fn validate_safe_rel_path(rel: &str) -> Res<PathBuf> {
    if rel.is_empty() || rel.contains('\0') || rel.contains('\\') || rel.starts_with('/') {
        return Err(format!("unsafe relative extraction path: {rel:?}"));
    }
    let mut out = PathBuf::new();
    for seg in rel.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(format!("unsafe relative path segment in {rel:?}"));
        }
        out.push(seg);
    }
    for comp in out.components() {
        if !matches!(comp, std::path::Component::Normal(_)) {
            return Err(format!("non-normal component in extraction path: {rel:?}"));
        }
    }
    Ok(out)
}

fn sha256_file(path: &Path) -> Res<String> {
    let bytes = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

fn collect_cache_manifest(cache_dir: &Path, version_id: &str, bundler_sha1: &str) -> Res<CacheIntegrityManifest> {
    let mut tracked = vec![
        cache_dir.join("versions").join(version_id).join(format!("server-{version_id}.jar")),
        cache_dir.join("generated").join("reports").join("packets.json"),
        cache_dir.join("generated").join("reports").join("commands.json"),
    ];
    collect_files_with_ext(&cache_dir.join("libraries"), "jar", &mut tracked)?;
    let mut files = BTreeMap::new();
    for path in tracked {
        let rel = path
            .strip_prefix(cache_dir)
            .map_err(|e| format!("strip prefix {}: {e}", path.display()))?
            .to_string_lossy()
            .replace('\\', "/");
        files.insert(rel, sha256_file(&path)?);
    }
    Ok(CacheIntegrityManifest {
        version: version_id.to_string(),
        bundler_sha1: bundler_sha1.to_string(),
        files,
    })
}

/// Verify cached `unbundled_jar` and every JAR under `libs_dir` match the exact entries embedded
/// inside the SHA-1-verified Mojang `bundler_jar`.
fn verify_unbundled_cache(
    bundler_jar: &Path,
    unbundled_jar: &Path,
    libs_dir: &Path,
) -> Res<bool> {
    let bundler_bytes =
        fs::read(bundler_jar).map_err(|e| format!("reading {}: {e}", bundler_jar.display()))?;
    let entries = zip_reader::read_central_directory(&bundler_bytes)?;

    let mut expected_versions: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut expected_libs: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for entry in &entries {
        if let Some(rel) = entry.name.strip_prefix("META-INF/versions/")
            && rel.ends_with(".jar")
        {
            let raw = zip_reader::read_entry(&bundler_bytes, entry)?;
            expected_versions.insert(rel.to_owned(), Sha1::digest(&raw).to_vec());
        } else if let Some(rel) = entry.name.strip_prefix("META-INF/libraries/")
            && rel.ends_with(".jar")
        {
            let raw = zip_reader::read_entry(&bundler_bytes, entry)?;
            expected_libs.insert(rel.to_owned(), Sha1::digest(&raw).to_vec());
        }
    }

    if expected_versions.is_empty() {
        return Ok(false);
    }

    match fs::symlink_metadata(unbundled_jar) {
        Ok(m) if !m.file_type().is_symlink() && m.is_file() => {}
        _ => return Ok(false),
    }
    let actual_server_sha1 = Sha1::digest(
        &fs::read(unbundled_jar)
            .map_err(|e| format!("reading {}: {e}", unbundled_jar.display()))?,
    )
    .to_vec();
    if !expected_versions.values().any(|d| d == &actual_server_sha1) {
        return Ok(false);
    }

    let mut actual_lib_paths = Vec::new();
    if collect_files_with_ext(libs_dir, "jar", &mut actual_lib_paths).is_err() {
        return Ok(false);
    }
    if actual_lib_paths.len() != expected_libs.len() {
        return Ok(false);
    }
    for p in actual_lib_paths {
        let Ok(rel) = p.strip_prefix(libs_dir) else {
            return Ok(false);
        };
        let rel_key = rel.to_string_lossy().replace('\\', "/");
        let Some(expected_digest) = expected_libs.get(&rel_key) else {
            return Ok(false);
        };
        let bytes = fs::read(&p).map_err(|e| format!("reading {}: {e}", p.display()))?;
        if Sha1::digest(&bytes).as_slice() != expected_digest.as_slice() {
            return Ok(false);
        }
    }

    Ok(true)
}

fn verify_cache_integrity(cache_dir: &Path, version_id: &str, bundler_sha1: &str) -> bool {
    let manifest_path = cache_dir.join(CACHE_INTEGRITY_FILE);
    let Ok(text) = fs::read_to_string(&manifest_path) else {
        return false;
    };
    let Ok(saved) = serde_json::from_str::<CacheIntegrityManifest>(&text) else {
        return false;
    };
    if saved.version != version_id || saved.bundler_sha1 != bundler_sha1 {
        return false;
    }
    match collect_cache_manifest(cache_dir, version_id, bundler_sha1) {
        Ok(actual) => actual == saved,
        Err(_) => false,
    }
}

fn write_cache_integrity(cache_dir: &Path, version_id: &str, bundler_sha1: &str) -> Res<()> {
    let manifest = collect_cache_manifest(cache_dir, version_id, bundler_sha1)?;
    let json = serde_json::to_string_pretty(&manifest)
        .map_err(|e| format!("serialize cache manifest: {e}"))?;
    fs::write(cache_dir.join(CACHE_INTEGRITY_FILE), json)
        .map_err(|e| format!("write {CACHE_INTEGRITY_FILE}: {e}"))
}

#[cfg(test)]
mod security_tests {
    use super::*;

    #[test]
    fn validate_safe_rel_path_rejects_zip_slip_and_allows_normal_paths() {
        for bad in ["../escape.json", "a/../../b.json", "/abs/path.json", "a\\b.json", "", "a/./b.json"] {
            assert!(validate_safe_rel_path(bad).is_err(), "{bad:?} must be rejected");
        }
        assert_eq!(
            validate_safe_rel_path("worldgen/biome/plains.json").unwrap(),
            PathBuf::from("worldgen/biome/plains.json")
        );
    }

    #[test]
    fn eula_audit_rejects_case_and_backslash_variants() {
        assert!(eula_audit::check_tracked_path("Crates/Data/Assets/blocks.json").is_some());
        assert!(eula_audit::check_tracked_path("crates\\data\\assets\\blocks.json").is_some());
        assert!(eula_audit::check_tracked_path(".VANILLA/server.jar").is_some());
        assert!(eula_audit::check_tracked_path("./crates/worldgen/assets/a.nbt").is_some());
    }
}
