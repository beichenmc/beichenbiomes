//! Automated Mojang EULA & public-hygiene compliance auditor (`check-eula`).
//!
//! Scans ALL git-tracked text files across the entire repository to ensure:
//! - Zero Mojang-copyrighted data files, archives, decompiled Java sources, or
//!   build-time asset baking regressions are tracked in git;
//! - Zero Mojang `.java` / `net/minecraft/` / `.vanilla/src` / Vineflower /
//!   decompiler references exist anywhere in tracked files (outside the small
//!   allowlist of BeichenMC-authored Java tools and policy docs);
//! - Zero omitted-`.java` Mojang class+line citations (e.g.
//!   `("ServerGamePacketListenerImpl", ":1409")` or `ServerPlayer.tick:123`)
//!   exist in `crates/`, `coverage/`, or `xtask/`;
//! - Zero private infrastructure / internal workflow leaks exist in tracked files;
//! - Zero forbidden internal/scratch directories are tracked in git.

use std::fs;
use std::path::Path;
use std::process::Command;

use crate::Res;

/// Directory prefixes that MUST NEVER be committed to git (extracted Mojang
/// assets, decompiler/ledger trees, private infra deploy trees, and scratch logs).
pub const FORBIDDEN_TRACKED_PREFIXES: &[&str] = &[
    "crates/data/assets/",
    "crates/loot/assets/",
    "crates/advancements/assets/",
    "crates/worldgen/assets/",
    "crates/beichen-world/assets/",
    "crates/beichen-menu/assets/",
    "crates/beichen-player/assets/",
    "crates/beichen-via/data/",
    "crates/beichen-bedrock/data/",
    "vanilla-data/",
    ".vanilla/",
    ".vanilla-cache/",
    "ledger/",
    "deploy/devlin/",
    "deploy/staging/",
    "deploy/meetups24h/",
    "tools/worldgen-probe/",
    "tools/bots/node262/",
    "tools/bots/node263/patches/",
];

/// Exact historical paths that previously held Mojang-derived JSON tables or decompile tracking diffs.
pub const FORBIDDEN_TRACKED_EXACT: &[&str] = &[
    "crates/beichen-menu/src/enchant_tags.json",
    "crates/beichen-player/src/entity/fixtures/entity_metadata.json",
    "tools/replay-viewer/beichen_replay_wasm.wasm",
    ".vanilla-assets-stamp.json",
    "docs/26.2-upgrade-diff.md",
    "docs/26.3-upgrade-diff.md",
];

/// Explicit policy documents and this auditor file itself, exempt from content scanning
/// because they document or test the prohibited patterns.
pub const CONTENT_SCAN_EXEMPT_FILES: &[&str] = &[
    "AGENTS.md",
    "docs/EULA_COMPLIANCE.md",
    "crates/vanilla-extract/src/eula_audit.rs",
];

/// Third-party / JAR-inspection tool files and attribution notices exempt ONLY from
/// `.java`/`net/minecraft/` citation scanning (still scanned for private infra leaks
/// and `FORBIDDEN_DOC_PHRASES`):
/// - `tools/parity/class_index.py`: JAR entry prefix filter (`("net/minecraft/", "com/mojang/")`)
/// - `THIRD_PARTY_NOTICES.md`: Horizon MIT attribution table naming upstream Horizon `.java` files
const THIRD_PARTY_SOURCE_SCAN_EXEMPT: &[&str] = &[
    "tools/parity/class_index.py",
    "THIRD_PARTY_NOTICES.md",
];

/// Core crates that MUST load Mojang-derived tables at runtime rather than baking
/// `assets/` data or via mapping archives via `build.rs`, `OUT_DIR`, or `include_bytes!`/`include_str!`.
const NO_BUILD_ASSET_BAKE_CRATES: &[&str] = &[
    "data",
    "worldgen",
    "loot",
    "advancements",
    "beichen-menu",
    "beichen-world",
    "beichen-player",
    "replay-wasm",
    "beichen-via",
    "beichen-bedrock",
];

/// File extensions that must never be committed under `crates/` (Mojang structures,
/// bytecode, JARs, sound/texture packs).
const FORBIDDEN_CRATE_EXTENSIONS: &[&str] = &[".nbt", ".jar", ".class", ".ogg", ".mcmeta"];

/// Private infrastructure / internal workflow tokens that must never appear in any
/// git-tracked text file (outside `CONTENT_SCAN_EXEMPT_FILES`).
const FORBIDDEN_INTERNAL_TOKENS: &[&str] = &[
    "espectral",
    "palanctral",
    "ovm1_base_url",
    "poll_secret",
    "devlin",
    "/root/wt/",
    "/root/scratch/",
    "/opt/beichen-staging",
    "origin/agenticai",
    "pre-receive-protect-agenticai",
];

/// Phrases that must NOT appear as positive claims in any git-tracked text file
/// (outside `CONTENT_SCAN_EXEMPT_FILES`).
const FORBIDDEN_DOC_PHRASES: &[&str] = &[
    "ported from the decompiled",
    "copied byte-for-byte",
    "copied verbatim from",
    "copied from vanilla 26.",
    "vineflower",
    "decompiled source",
    "decompilation of the above",
    "clean-room",
    "clean room",
];

/// Known Minecraft NBT tag names that legitimately appear as `TagName:<integer>`
/// in comments and tests (e.g. `Age:0`, `PickupDelay:32767`).
const ALLOWED_NBT_TAG_KEYS: &[&str] = &[
    "Age",
    "Air",
    "CanPickUpLoot",
    "Count",
    "CustomModelData",
    "CustomNameVisible",
    "Damage",
    "DataVersion",
    "DisabledSlots",
    "FallFlying",
    "Fire",
    "Fuse",
    "Glowing",
    "Health",
    "Invul",
    "LeftHanded",
    "MaxUses",
    "NoAI",
    "PersistenceRequired",
    "PickupDelay",
    "PortalCooldown",
    "Silent",
    "Size",
    "Slot",
    "Xp",
];

/// Known non-Java project/config file extensions whose `file.ext:NNN` references are
/// legitimate internal pointers rather than Mojang source-line citations.
const ALLOWED_PROJECT_LINE_EXTS: &[&str] = &[
    ".rs",
    ".toml",
    ".yml",
    ".yaml",
    ".json",
    ".md",
    ".txt",
    ".wit",
    ".py",
    ".sh",
    ".js",
    ".ts",
    ".html",
    ".css",
    ".xml",
    ".cfg",
    ".ini",
    ".lock",
    ".properties",
];

pub fn check_eula(root: &Path) -> Res<i32> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z"])
        .output()
        .map_err(|e| format!("git ls-files failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git ls-files exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    let mut tracked_files: Vec<String> = Vec::new();
    let mut violations: Vec<String> = Vec::new();
    let mut forbidden_asset_hits: Vec<String> = Vec::new();

    for raw in out.stdout.split(|&b| b == 0) {
        if raw.is_empty() {
            continue;
        }
        let path = String::from_utf8_lossy(raw).replace('\\', "/");

        if let Some(reason) = check_tracked_path(&path) {
            if forbidden_asset_hits.len() < 30 {
                forbidden_asset_hits.push(format!("  - {path} ({reason})"));
            } else if forbidden_asset_hits.len() == 30 {
                forbidden_asset_hits.push("  - ... (additional tracked disallowed paths omitted)".into());
            }
            violations.push(path.clone());
        }
        tracked_files.push(path);
    }

    if root.join("ledger").exists() {
        forbidden_asset_hits.push("  - ledger/ (decompilation/porting ledger directory must not exist)".into());
        violations.push("ledger/".into());
    }

    tracked_files.sort();

    let mut content_hits: Vec<String> = Vec::new();
    let mut content_violation_count = 0usize;

    for rel in &tracked_files {
        if is_content_scan_exempt(rel) {
            continue;
        }
        let full = root.join(rel);
        let Ok(text) = fs::read_to_string(&full) else {
            // Skip deleted-in-working-tree or non-UTF-8 binary files.
            continue;
        };
        if text.as_bytes().contains(&0) {
            continue;
        }
        let check_omitted_lines = should_scan_omitted_java_lines(rel);
        for (idx, line) in text.lines().enumerate() {
            if let Some(reason) = scan_tracked_file_line(rel, line, check_omitted_lines) {
                content_violation_count += 1;
                if content_hits.len() < 50 {
                    content_hits.push(format!("  - {rel}:{}: {reason}", idx + 1));
                } else if content_hits.len() == 50 {
                    content_hits.push("  - ... (additional content violations omitted)".into());
                }
            }
        }
    }

    scan_runtime_asset_regressions(&root.join("crates"), &mut content_hits, &mut content_violation_count);

    if violations.is_empty() && content_violation_count == 0 {
        println!(
            "EULA check PASSED: scanned {} tracked files; 0 disallowed paths, 0 .java/decompilation/line citations, 0 internal leaks.",
            tracked_files.len()
        );
        return Ok(0);
    }

    eprintln!("EULA check FAILED:");
    if !violations.is_empty() {
        eprintln!(
            "  Found {} disallowed tracked path(s) in git index:",
            violations.len()
        );
        for line in &forbidden_asset_hits {
            eprintln!("{line}");
        }
    }
    if content_violation_count > 0 {
        eprintln!(
            "  Found {content_violation_count} disallowed citation / leak / asset-bake violation(s) across tracked files:"
        );
        for line in &content_hits {
            eprintln!("{line}");
        }
    }
    eprintln!(
        "\nRemediation: remove Mojang assets/internal infra files from git (`git rm ...`), keep them in .gitignore,\n\
         strip any .java/omitted-line/decompilation citations and private infra tokens from tracked files, and extract\n\
         assets locally via `cargo run -p beichen-vanilla-extract -- extract --accept-eula`."
    );
    Ok(1)
}

pub fn is_content_scan_exempt(rel: &str) -> bool {
    let norm = rel.replace('\\', "/");
    let trimmed = norm.trim_start_matches("./");
    CONTENT_SCAN_EXEMPT_FILES.contains(&trimmed)
}

fn should_scan_omitted_java_lines(rel: &str) -> bool {
    let norm = rel.replace('\\', "/");
    let trimmed = norm.trim_start_matches("./");
    (trimmed.starts_with("crates/") && (trimmed.ends_with(".rs") || trimmed.ends_with(".wit")))
        || (trimmed.starts_with("coverage/") && trimmed.ends_with(".toml"))
        || (trimmed.starts_with("xtask/") && trimmed.ends_with(".rs"))
        || (trimmed.starts_with("fuzz/") && trimmed.ends_with(".rs"))
}

/// Scans a single line of any git-tracked text file for Mojang `.java` / decompiler
/// citations, forbidden verbatim-copy claims, private infra leaks, and (when enabled)
/// omitted-`.java` Mojang class+line citations.
pub fn scan_tracked_file_line(
    rel: &str,
    line: &str,
    check_omitted_lines: bool,
) -> Option<&'static str> {
    if let Some(reason) = scan_internal_leak_violations(line) {
        return Some(reason);
    }
    let norm = rel.replace('\\', "/");
    let trimmed = norm.trim_start_matches("./");
    if !THIRD_PARTY_SOURCE_SCAN_EXEMPT.contains(&trimmed) {
        if let Some(reason) = scan_source_line_violations(line) {
            return Some(reason);
        }
    }
    let lower = line.to_ascii_lowercase();
    for &phrase in FORBIDDEN_DOC_PHRASES {
        if lower.contains(phrase) {
            let negated = (phrase == "vineflower" && lower.contains("no vineflower"))
                || (phrase.contains("decompil") && lower.contains("no decompil"));
            if !negated {
                return Some("forbidden decompilation/verbatim-copy/clean-room claim");
            }
        }
    }
    if check_omitted_lines {
        if let Some(reason) = scan_omitted_java_line_citation(line) {
            return Some(reason);
        }
    }
    None
}

/// Legitimate BeichenMC-authored Java tool filenames allowed in source/doc references.
fn is_allowed_tool_java(name: &str) -> bool {
    if matches!(
        name,
        "Extractor.java"
            | "VanillaBootstrap.java"
            | "RequiresCorrectToolDump.java"
            | "RulesOracle.java"
            | "ParityData.java"
            | "ParityFacts.java"
            | "VanillaZombieCases.java"
            | "EaseDump.java"
            | "DecodeTap.java"
            | "TapContext.java"
            | "DecodeProbe.java"
    ) {
        return true;
    }
    if let Some(stem) = name.strip_prefix("Vanilla").and_then(|s| s.strip_suffix(".java")) {
        return !stem.is_empty() && (stem.ends_with("Oracle") || stem.ends_with("Dump"));
    }
    false
}

/// Legitimate BeichenMC-authored Java tool file paths allowed to be tracked in git.
fn is_allowed_tracked_java_path(lower: &str) -> bool {
    matches!(
        lower,
        "tools/extractor/extractor.java"
            | "tools/extractor/vanillabootstrap.java"
            | "tools/extractor/requirescorrecttooldump.java"
            | "tools/rules-oracle/rulesoracle.java"
            | "tools/rules-oracle2/rulesoracle.java"
            | "crates/beichen-world/tests/data/easedump.java"
    ) || lower.starts_with("tools/parity/java/")
        || lower.starts_with("tools/decode-tap/")
}

/// Checks a single line for disallowed `.java` or decompilation citations.
pub fn scan_source_line_violations(line: &str) -> Option<&'static str> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i + 5 <= bytes.len() {
        if &bytes[i..i + 5] == b".java" {
            let after = bytes.get(i + 5).copied();
            let is_word_end = after.is_none_or(|b| !b.is_ascii_alphanumeric() && b != b'_');
            if is_word_end {
                // Check for `.java.patch` or `.java:<digits>`
                if line[i..].starts_with(".java.patch") {
                    return Some("decompiled .java.patch citation");
                }
                if after == Some(b':')
                    && bytes.get(i + 6).is_some_and(|b| b.is_ascii_digit())
                {
                    return Some("decompiled .java:line citation");
                }
                // Walk backwards to get the filename token.
                let mut start = i;
                while start > 0 {
                    let b = bytes[start - 1];
                    if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b == b'.' {
                        start -= 1;
                    } else {
                        break;
                    }
                }
                let fname = &line[start..i + 5];
                // Ignore lowercase property accesses like `args.java` or `a.java`
                // unless preceded by a path separator (`/` or `\`) which indicates a file path.
                let preceded_by_slash = start > 0 && matches!(bytes[start - 1], b'/' | b'\\');
                let stem_starts_upper = fname.as_bytes().first().is_some_and(|b| b.is_ascii_uppercase());
                if (preceded_by_slash || stem_starts_upper) && !is_allowed_tool_java(fname) {
                    return Some("Mojang .java source citation");
                }
            }
            i += 5;
        } else {
            i += 1;
        }
    }

    let lower = line.to_ascii_lowercase();
    if lower.contains(".vanilla/src") || lower.contains("net/minecraft/") {
        return Some("decompiled vanilla source path citation");
    }
    if (lower.contains("decompil") || lower.contains("vineflower"))
        && !lower.contains("no decompilation")
        && !lower.contains("no decompiler")
        && !lower.contains("no vineflower")
        && !lower.contains("without decompilation")
    {
        return Some("decompiler/Vineflower reference");
    }
    None
}

/// Checks a single line for private infrastructure / internal workflow leaks.
pub fn scan_internal_leak_violations(line: &str) -> Option<&'static str> {
    let lower = line.to_ascii_lowercase();
    for token in FORBIDDEN_INTERNAL_TOKENS {
        if lower.contains(token) {
            return Some("private infrastructure / internal leak");
        }
    }
    None
}

/// Checks a single line under `docs/` (or any public text file) for Mojang `.java` /
/// decompilation citations or private infrastructure leaks.
pub fn scan_doc_line_violations(line: &str) -> Option<&'static str> {
    scan_tracked_file_line("docs/", line, false)
}

/// Detects omitted-`.java` Mojang class+line citations such as:
/// - `(`ServerGamePacketListenerImpl`, `:1409`)`
/// - `ServerPlayer.onInsideBlock:570-572`
/// - `ServerGamePacketListenerImpl.tick():292-294`
/// - `AbstractArrow:441`
/// - `(:1048-1062)`, `(`…:274-276`)`, `// :107`
/// - `26.3:2142-2145`, `java:12`
///
/// Allows legitimate non-Mojang colons: Rust/config file refs (`play.rs:42`,
/// `bukkit.yml:25`), URLs (`https://...:8080`), IP/localhost ports (`127.0.0.1:25565`,
/// `[::1]:25565`, `":25565"`), Rust format specs (`{:02}`), JSON (`"color":16733525`),
/// `minecraft:11`, bit-widths (`x:26`), ratios/times (`1:8`, `12:34:56`), and
/// known NBT tag literals (`Age:0`, `PickupDelay:32767`, `DisabledSlots:16`).
pub fn scan_omitted_java_line_citation(line: &str) -> Option<&'static str> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        if bytes[i] != b':' {
            i += 1;
            continue;
        }
        // Skip `::` Rust path separators.
        if (i > 0 && bytes[i - 1] == b':') || (i + 1 < len && bytes[i + 1] == b':') {
            i += 1;
            continue;
        }
        // Must be immediately followed by 1..=5 ASCII digits.
        let num_start = i + 1;
        let mut num_end = num_start;
        while num_end < len && bytes[num_end].is_ascii_digit() {
            num_end += 1;
        }
        let digit_len = num_end - num_start;
        if digit_len == 0 || digit_len > 5 {
            i += 1;
            continue;
        }
        // Reject `:123abc` or `:12:34` (time/hex/id — only when `:` is followed by a digit)
        // so `ClassName:213:` followed by prose is still caught.
        let after = bytes.get(num_end).copied();
        let is_time_colon =
            after == Some(b':') && bytes.get(num_end + 1).is_some_and(|b| b.is_ascii_digit());
        if after.is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_') || is_time_colon {
            i = num_end;
            continue;
        }
        // Detect optional range suffix `-<digits>` or `–<digits>`.
        let has_range = line[num_end..].starts_with('-')
            && line[num_end + 1..].as_bytes().first().is_some_and(|b| b.is_ascii_digit())
            || line[num_end..].starts_with('–')
                && line[num_end + '–'.len_utf8()..]
                    .as_bytes()
                    .first()
                    .is_some_and(|b| b.is_ascii_digit());

        // Inspect what precedes `:`.
        let prev = if i > 0 { Some(bytes[i - 1]) } else { None };

        // Case A: Standalone `:NNN` or `…:NNN` or `...:NNN` (not preceded by word, digit, `"`, `'`, `{`, `]`).
        let is_ellipsis_before = (i >= 3 && &bytes[i - 3..i] == b"...")
            || (i >= 3 && &bytes[i - 3..i] == "…".as_bytes());
        if is_ellipsis_before {
            if digit_len >= 2 || has_range {
                return Some("omitted-.java ellipsis:line citation");
            }
            i = num_end;
            continue;
        }

        if prev.is_none_or(|b| matches!(b, b'(' | b'[' | b'`' | b',' | b';' | b' ' | b'\t' | b'/')) {
            // Standalone `:NNN` (require >=2 digits or an explicit `-MMM` line range to avoid `:0` / `:1`).
            if digit_len >= 2 || has_range {
                // Skip if preceded by `//` with no space (URL scheme `http://:123` impossible, but be safe).
                let is_scheme = i >= 2 && &bytes[i - 2..i] == b"//";
                if !is_scheme {
                    return Some("omitted-.java standalone :line citation");
                }
            }
            i = num_end;
            continue;
        }

        // Skip `"key":123`, `':123'`, `{:02}`, `[::1]:25565`.
        if matches!(prev, Some(b'"' | b'\'' | b'{' | b']')) {
            i = num_end;
            continue;
        }

        // Case B: Digit before `:` — normally a ratio/time/port (`1:8`, `12:34`, `127.0.0.1:25565`),
        // EXCEPT `26.<d>:<2..5 digits>` (Minecraft version + source line like `26.3:2142-2145`).
        if prev.is_some_and(|b| b.is_ascii_digit()) {
            let mut tok_start = i;
            while tok_start > 0 {
                let b = bytes[tok_start - 1];
                if b.is_ascii_digit() || b == b'.' {
                    tok_start -= 1;
                } else {
                    break;
                }
            }
            let tok = &line[tok_start..i];
            if tok.starts_with("26.") && tok.matches('.').count() == 1 && (digit_len >= 2 || has_range) {
                return Some("omitted-.java version:line citation");
            }
            i = num_end;
            continue;
        }

        // Case C: Identifier (optionally ending in `()`) before `:`.
        let mut ident_end = i;
        if ident_end >= 2 && &bytes[ident_end - 2..ident_end] == b"()" {
            ident_end -= 2;
        }
        let mut tok_start = ident_end;
        while tok_start > 0 {
            let b = bytes[tok_start - 1];
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-' || b == b'/' {
                tok_start -= 1;
            } else {
                break;
            }
        }
        let token = &line[tok_start..ident_end];
        if token.is_empty() {
            i = num_end;
            continue;
        }

        let token_lower = token.to_ascii_lowercase();
        // Skip URLs/namespaces/hosts (`minecraft:11`, `localhost:25565`, `http:...`, `example.com:8080`).
        if matches!(
            token_lower.as_str(),
            "minecraft" | "localhost" | "http" | "https" | "mysql" | "ws" | "wss" | "tcp" | "udp" | "file"
        ) || token_lower.ends_with(".local")
            || token_lower.ends_with(".com")
            || token_lower.ends_with(".org")
            || token_lower.ends_with(".net")
            || token_lower.ends_with(".io")
            || token_lower.ends_with(".top")
            || token_lower.ends_with(".lan")
        {
            i = num_end;
            continue;
        }
        // Skip legitimate project file references (`play.rs:42`, `bukkit.yml:25`, `Cargo.toml:10`).
        if ALLOWED_PROJECT_LINE_EXTS.iter().any(|ext| token_lower.ends_with(ext)) {
            i = num_end;
            continue;
        }
        // Catch `java:12`.
        if token_lower == "java" {
            return Some("omitted-.java java:line citation");
        }
        // Catch `.patch:NNN` (e.g. Paper patch line citations).
        if token_lower.ends_with(".patch") {
            return Some("decompiled .patch:line citation");
        }

        // Extract the last path segment (after `/`) to inspect class/method shape.
        let seg = token.rsplit('/').next().unwrap_or(token);
        let first_byte = seg.as_bytes().first().copied().unwrap_or(0);

        if first_byte.is_ascii_uppercase() {
            // `ClassName.method:NNN` or `ClassName.method():NNN`
            if seg.contains('.') {
                return Some("omitted-.java Class.method:line citation");
            }
            // `ClassName:NNN-MMM` (explicit line range)
            if has_range {
                return Some("omitted-.java Class:line-range citation");
            }
            // `MultiWordClassName:NNN` (CamelCase: 2+ uppercase and 1+ lowercase letters,
            // >=2 digits, not a float like `MOVE:15.5`, not a known NBT tag, and not an
            // SNBT compound key-value pair like `{InLove:600}` or `,LootTableSeed:4242}`).
            let is_snbt_field = tok_start > 0
                && matches!(bytes[tok_start - 1], b'{' | b',')
                && matches!(after, Some(b',' | b'}'));
            let is_float =
                after == Some(b'.') && bytes.get(num_end + 1).is_some_and(|b| b.is_ascii_digit());
            let upper_count = seg.bytes().filter(|b| b.is_ascii_uppercase()).count();
            let has_lower = seg.bytes().any(|b| b.is_ascii_lowercase());
            if !is_snbt_field
                && !is_float
                && has_lower
                && upper_count >= 2
                && digit_len >= 2
                && !ALLOWED_NBT_TAG_KEYS.contains(&seg)
            {
                return Some("omitted-.java Class:line citation");
            }
        } else if first_byte.is_ascii_lowercase() && has_range && !seg.contains('.') {
            // `camelCaseMethod:123-456` or `method:34-38` (explicit line range on an identifier,
            // excluding single-letter bit widths).
            if seg.len() >= 2 {
                return Some("omitted-.java method:line-range citation");
            }
        }

        i = num_end;
    }

    None
}

pub fn check_tracked_path(p: &str) -> Option<&'static str> {
    let norm = p.replace('\\', "/");
    let lower = norm.trim_start_matches("./").to_ascii_lowercase();
    for prefix in FORBIDDEN_TRACKED_PREFIXES {
        if lower.starts_with(&prefix.to_ascii_lowercase()) {
            return Some("forbidden asset, private infra, or decompiler directory must not be tracked");
        }
    }
    if lower.starts_with("run/") && lower != "run/.gitkeep" {
        return Some("run/ scratch logs and runtime artifacts must not be tracked");
    }
    for exact in FORBIDDEN_TRACKED_EXACT {
        if lower == exact.to_ascii_lowercase() {
            return Some("extracted Mojang asset file must be gitignored");
        }
    }
    if lower.ends_with("/en_us.json") || lower == "en_us.json" {
        return Some("Mojang en_us.json localization table must not be tracked");
    }
    if lower.ends_with("/language.json") || lower == "language.json" {
        return Some("Mojang language.json localization table must not be tracked");
    }
    let file_name = lower.rsplit('/').next().unwrap_or(&lower);
    if file_name.starts_with("minecraft-data") && file_name.ends_with(".patch") {
        return Some("minecraft-data patch diff embeds Mojang-derived tables and must not be tracked");
    }
    if lower.ends_with("/mappings.bin.zlib") || lower == "mappings.bin.zlib" {
        return Some("Mojang-derived mappings archive must be generated locally and never tracked");
    }
    if lower.ends_with(".mcpack")
        || lower.ends_with(".mcworld")
        || file_name == "bedrock_server.exe"
        || file_name == "bedrock_server"
    {
        return Some("Mojang Bedrock Dedicated Server binary or pack archive must not be tracked");
    }
    if lower.ends_with("vineflower.jar")
        || lower.starts_with(".vanilla")
        || lower.contains("/.vanilla")
        || lower.starts_with("ledger/")
        || lower == "ledger"
        || lower.ends_with(".java.patch")
    {
        return Some("vanilla jar/decompiler/ledger artifact must not be tracked");
    }
    if lower.ends_with(".java") && !is_allowed_tracked_java_path(&lower) {
        return Some("unlisted .java source file must not be tracked");
    }
    if lower.starts_with("crates/") {
        for ext in FORBIDDEN_CRATE_EXTENSIONS {
            if lower.ends_with(ext) {
                return Some("binary/NBT/JAR/class Mojang artifact under crates/");
            }
        }
    }
    if lower.starts_with("tools/replay-viewer/") && lower.ends_with(".wasm") {
        return Some("compiled replay-viewer WASM binary must not be tracked");
    }
    None
}

/// Checks a single line in a core crate for `OUT_DIR` or `assets/` asset baking.
pub fn scan_asset_embed_violation(line: &str) -> Option<&'static str> {
    let trimmed = line.trim();
    if trimmed.starts_with("//") {
        return None;
    }
    if line.contains("OUT_DIR")
        && (line.contains("include!") || line.contains("include_bytes!") || line.contains("include_str!"))
    {
        return Some("OUT_DIR asset include regression in runtime-asset crate");
    }
    if (line.contains("include_bytes!") || line.contains("include_str!"))
        && (line.contains("assets/") || line.contains("assets\\\\") || line.contains("mappings.bin.zlib"))
    {
        return Some("compile-time Mojang/via asset embed regression in runtime-asset crate");
    }
    None
}

fn scan_runtime_asset_regressions(
    crates_root: &Path,
    hits: &mut Vec<String>,
    total: &mut usize,
) {
    for &crate_dir in NO_BUILD_ASSET_BAKE_CRATES {
        let base = crates_root.join(crate_dir);
        if base.join("build.rs").is_file() {
            *total += 1;
            if hits.len() < 50 {
                hits.push(format!(
                    "  - crates/{crate_dir}/build.rs: build-time Mojang asset generator must not exist"
                ));
            }
        }
        for sub in ["src", "tests"] {
            scan_dir_asset_embeds(crates_root, &base.join(sub), hits, total);
        }
    }
}

fn scan_dir_asset_embeds(
    crates_root: &Path,
    dir: &Path,
    hits: &mut Vec<String>,
    total: &mut usize,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            scan_dir_asset_embeds(crates_root, &path, hits, total);
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let Ok(rel) = path.strip_prefix(crates_root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            if let Some(reason) = scan_asset_embed_violation(line) {
                *total += 1;
                if hits.len() < 50 {
                    hits.push(format!("  - crates/{rel_str}:{}: {reason}", idx + 1));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_mojang_asset_paths_and_allows_original_assets() {
        assert!(check_tracked_path("crates/data/assets/blocks.json").is_some());
        assert!(check_tracked_path("crates/data/assets/en_us.json").is_some());
        assert!(check_tracked_path("crates/worldgen/assets/structure/village/a.nbt").is_some());
        assert!(check_tracked_path("crates/loot/assets/blocks/stone.json").is_some());
        assert!(check_tracked_path("crates/advancements/assets/advancement/story/root.json").is_some());
        assert!(check_tracked_path("crates/beichen-world/assets/timelines.json").is_some());
        assert!(check_tracked_path("crates/beichen-menu/assets/recipes.json").is_some());
        assert!(check_tracked_path("crates/beichen-menu/src/enchant_tags.json").is_some());
        assert!(check_tracked_path("crates/beichen-player/assets/entity_metadata.json").is_some());
        assert!(check_tracked_path("crates/beichen-player/src/entity/fixtures/entity_metadata.json").is_some());
        assert!(check_tracked_path("crates/beichen-via/data/mappings.bin.zlib").is_some());
        assert!(check_tracked_path("crates/beichen-bedrock/data/mappings.bin.zlib").is_some());
        assert!(check_tracked_path("vanilla-data/bedrock/mappings.bin.zlib").is_some());
        assert!(check_tracked_path("packs/vanilla.mcpack").is_some());
        assert!(check_tracked_path("worlds/demo.mcworld").is_some());
        assert!(check_tracked_path("bedrock_server.exe").is_some());
        assert!(check_tracked_path("tools/bds/bedrock_server").is_some());
        assert!(check_tracked_path("versions/bedrock/1.26.66.1.toml").is_none());
        assert!(check_tracked_path("mappings.bin.zlib").is_some());
        assert!(check_tracked_path("deploy/via/mappings.bin.zlib").is_some());
        assert!(check_tracked_path("crates/server/foo.jar").is_some());
        assert!(check_tracked_path("ledger/ports.toml").is_some());
        assert!(check_tracked_path("docs/26.3-upgrade-diff.md").is_some());
        assert!(check_tracked_path("tools/replay-viewer/beichen_replay_wasm.wasm").is_some());
        assert!(check_tracked_path("tools/replay-viewer/other.wasm").is_some());
        assert!(check_tracked_path("tools/bots/node262/package.json").is_some());
        assert!(check_tracked_path("tools/bots/node262/patches/minecraft-data+3.117.0.patch").is_some());
        assert!(check_tracked_path("tools/bots/node263/patches/minecraft-data+3.117.0.patch").is_some());
        assert!(check_tracked_path("tools/bots/node263/patches/mineflayer+4.39.0.patch").is_some());
        assert!(check_tracked_path("patches/minecraft-data+3.117.0.patch").is_some());
        assert!(check_tracked_path("minecraft-data+3.119.0.patch").is_some());
        assert!(check_tracked_path("language.json").is_some());
        assert!(check_tracked_path("data/pc/26.2/language.json").is_some());

        // Original BeichenMC assets MUST remain allowed!
        assert!(check_tracked_path("crates/paper/assets/schema.json").is_none());
        assert!(check_tracked_path("crates/profiler/assets/viewer.html").is_none());
        assert!(check_tracked_path("crates/beichen-proxy/src/main.rs").is_none());
        assert!(check_tracked_path("crates/server/src/main.rs").is_none());
        assert!(check_tracked_path("versions/26.3.toml").is_none());
        assert!(check_tracked_path("tools/bots/node263/package.json").is_none());
        assert!(check_tracked_path("tools/bots/node263/install.sh").is_none());
    }

    #[test]
    fn rejects_forbidden_infra_and_scratch_directories() {
        assert!(check_tracked_path("deploy/devlin/install.sh").is_some());
        assert!(check_tracked_path("deploy/staging/README.md").is_some());
        assert!(check_tracked_path("deploy/meetups24h/server.toml").is_some());
        assert!(check_tracked_path("tools/worldgen-probe/Probe.java").is_some());
        assert!(check_tracked_path("tools/worldgen-probe/trace/patch-sources.py").is_some());
        assert!(check_tracked_path("run/matrix.log").is_some());
        assert!(check_tracked_path("run/park-t2/gdb.txt").is_some());

        // Public deploy files and empty run/.gitkeep stay allowed.
        assert!(check_tracked_path("deploy/proxy/README.md").is_none());
        assert!(check_tracked_path("run/.gitkeep").is_none());
    }

    #[test]
    fn rejects_unlisted_tracked_java_files_and_allows_beichen_tools() {
        assert!(check_tracked_path("tools/worldgen-probe/Probe.java").is_some());
        assert!(check_tracked_path("crates/server/ServerPlayer.java").is_some());
        assert!(check_tracked_path("tools/custom/FeatureTrace.java").is_some());

        assert!(check_tracked_path("tools/extractor/Extractor.java").is_none());
        assert!(check_tracked_path("tools/extractor/VanillaBootstrap.java").is_none());
        assert!(check_tracked_path("tools/extractor/RequiresCorrectToolDump.java").is_none());
        assert!(check_tracked_path("tools/parity/java/dev/beichen/parity/VanillaMoveOracle.java").is_none());
    }

    #[test]
    fn rejects_runtime_asset_embed_regressions_and_allows_test_fixtures() {
        assert!(scan_asset_embed_violation(r#"include_bytes!("../assets/blocks.bin")"#).is_some());
        assert!(scan_asset_embed_violation(r#"include_bytes!("../data/mappings.bin.zlib")"#).is_some());
        assert!(scan_asset_embed_violation(r#"include_str!("../../assets/recipes.json")"#).is_some());
        assert!(scan_asset_embed_violation(r#"include!(concat!(env!("OUT_DIR"), "/table.rs"));"#).is_some());

        assert!(scan_asset_embed_violation(r#"include_str!("../tests/fixtures/blending-26_3.json")"#).is_none());
        assert!(scan_asset_embed_violation(r#"// include_bytes!("../assets/foo")"#).is_none());
        assert!(scan_asset_embed_violation(r#"// include_bytes!("../data/mappings.bin.zlib")"#).is_none());
    }

    #[test]
    fn rejects_java_source_citations_and_allows_tools() {
        assert!(scan_source_line_violations("// ChunkMap.java:1038-1040").is_some());
        assert!(scan_source_line_violations("/// `net/minecraft/world/entity/Mob.java`").is_some());
        assert!(scan_source_line_violations("//! `.vanilla/src/net/minecraft/`").is_some());
        assert!(scan_source_line_violations("// ported from the decompiled source").is_some());
        assert!(scan_source_line_violations("assert!(ok, \"TemptGoal.java:53\");").is_some());
        assert!(scan_source_line_violations("//! `tools/worldgen-probe/Probe.java`").is_some());
        assert!(scan_source_line_violations("java = \"net/minecraft/world/level/block/AirBlock.java\"").is_some());

        assert!(scan_source_line_violations(r#".arg(ext_dir.join("Extractor.java"))"#).is_none());
        assert!(scan_source_line_violations("tools/extractor/VanillaBootstrap.java").is_none());
        assert!(scan_source_line_violations("tools/extractor/RequiresCorrectToolDump.java").is_none());
        assert!(scan_source_line_violations("VanillaMoveOracle.java").is_none());
        assert!(scan_source_line_violations("// Strictly NO decompilation and NO Vineflower.").is_none());
        assert!(scan_source_line_violations("pin.java_major").is_none());
        assert!(scan_source_line_violations("proc, fh = start_server(inst, args.xmx, args.java,").is_none());
        assert!(scan_source_line_violations("javaBin: a.java || 'java',").is_none());
    }

    #[test]
    fn rejects_omitted_java_line_citations_and_allows_legitimate_colons() {
        // Omitted-.java patterns that MUST be rejected:
        assert!(scan_omitted_java_line_citation("/// (`ServerGamePacketListenerImpl`, `:1409`);").is_some());
        assert!(scan_omitted_java_line_citation("// `LivingEntity.setSprinting`, `:2308-2317`").is_some());
        assert!(scan_omitted_java_line_citation("/// `ServerGamePacketListenerImpl.handleUseItemOn:1420`").is_some());
        assert!(scan_omitted_java_line_citation("/// (`ServerGamePacketListenerImpl.tick():292-294`)").is_some());
        assert!(scan_omitted_java_line_citation("// (`AbstractArrow:441`)").is_some());
        assert!(scan_omitted_java_line_citation("/// `ServerPlayer.onInsideBlock` `:570-572`").is_some());
        assert!(scan_omitted_java_line_citation("/// `AbstractFurnaceBlockEntity.getBurnDuration` (`…:274-276`)").is_some());
        assert!(scan_omitted_java_line_citation("// `ServerGamePacketListenerImpl` jump detection (`...:1122-1124`)").is_some());
        assert!(scan_omitted_java_line_citation("//! Flight claims (`ServerGamePacketListenerImpl.handlePlayerAbilities`, 26.3:2142-2145)").is_some());
        assert!(scan_omitted_java_line_citation("/// `SetWalkTargetFromAttackTargetIfTargetOutOfReach` — java:12.").is_some());
        assert!(scan_omitted_java_line_citation("let top_pos = BlockPos::new(x, y, z); // :32").is_some());
        assert!(scan_omitted_java_line_citation("/// `updateShape:74-85`").is_some());
        assert!(scan_omitted_java_line_citation("/// Paper `0003-Entity-Activation-Range-2.0.patch:231`").is_some());
        assert!(scan_omitted_java_line_citation("assert!(ok, \"keeps health (:1671)\");").is_some());
        assert!(scan_omitted_java_line_citation("assert!(ok, \"0 disables (ServerChunkCache:213: ticks != 0)\");").is_some());

        // Legitimate colons that MUST remain allowed:
        assert!(scan_omitted_java_line_citation("\"teleport:16:true\"").is_none());
        assert!(scan_omitted_java_line_citation("// see `crates/server/src/play.rs:42-60`").is_none());
        assert!(scan_omitted_java_line_citation("/// Paper `bukkit.yml:25` and `Cargo.toml:10`").is_none());
        assert!(scan_omitted_java_line_citation("let addr = \"127.0.0.1:25565\";").is_none());
        assert!(scan_omitted_java_line_citation("let bind = \":25565\";").is_none());
        assert!(scan_omitted_java_line_citation("let url = \"https://example.com:8080/status\";").is_none());
        assert!(scan_omitted_java_line_citation("let s = format!(\"{:02}:{:02}\", m, s);").is_none());
        assert!(scan_omitted_java_line_citation("/// `{\"uuid\":\"...\",\"color\":16733525}`").is_none());
        assert!(scan_omitted_java_line_citation("/// `BlockPos.asLong` — x:26 @38, z:26 @12, y:12 @0.").is_none());
        assert!(scan_omitted_java_line_citation("/// `minecraft:11` ratio 1:8 at 12:34:56").is_none());
        assert!(scan_omitted_java_line_citation("/// pin `Age:0`, `Size:3`, `PickupDelay:32767`, `DisabledSlots:16`").is_none());
        assert!(scan_omitted_java_line_citation(r#""{NoAI:1b,Tame:1b,InLove:600}""#).is_none());
        assert!(scan_omitted_java_line_citation(r#""{{LootTable:\"{BASTION}\",LootTableSeed:4242}}""#).is_none());
        assert!(scan_omitted_java_line_citation(r#"assert!(events.contains(&"MOVE:15.5,65.00,-3.5".to_string()));"#).is_none());
        assert!(scan_omitted_java_line_citation("std::path::PathBuf::new()").is_none());
    }

    #[test]
    fn rejects_private_infra_and_internal_leaks() {
        for sample in [
            "deployed on espectral.es",
            "source: `monorepo/espectral_meetups`",
            "configured via `PALANCTRAL_SERVER_ALIAS`",
            "uses `OVM1_BASE_URL` and `POLL_SECRET`",
            "host devLIN runs the staging gate",
            "git worktree add -b wt/prof /root/wt/prof origin/agenticai",
            "run dir /root/scratch/prof/run",
            "BASE=/opt/beichen-staging/vanilla",
            "hook pre-receive-protect-agenticai",
            "copied verbatim from .vanilla/generated/data/minecraft/loot_table",
        ] {
            assert!(
                scan_tracked_file_line("crates/profiler/README.md", sample, false).is_some(),
                "expected leak rejection for: {sample}"
            );
        }

        assert!(scan_tracked_file_line("crates/profiler/README.md", "git worktree add -b prof ../prof main", false).is_none());
        assert!(scan_doc_line_violations("`egress.http-deliver(requests, retry)` queues outbound HTTP.").is_none());
    }

    #[test]
    fn rejects_clean_room_phrases_including_in_third_party_notices() {
        assert!(
            scan_tracked_file_line("THIRD_PARTY_NOTICES.md", "implements clean-room Rust wire codecs", false)
                .is_some()
        );
        assert!(
            scan_tracked_file_line("THIRD_PARTY_NOTICES.md", "Clean room protocol codecs", false)
                .is_some()
        );
        assert!(
            scan_tracked_file_line("README.md", "clean-room implementation with no decompilation", false)
                .is_some()
        );
        assert!(
            scan_tracked_file_line("THIRD_PARTY_NOTICES.md", "deployed on espectral.es", false)
                .is_some()
        );
        assert!(
            scan_tracked_file_line("THIRD_PARTY_NOTICES.md", "implements independent Rust wire codecs", false)
                .is_none()
        );
        assert!(
            scan_tracked_file_line(
                "THIRD_PARTY_NOTICES.md",
                "the client-driven runner (`RedstoneDiff.java`, `tick step 1`)",
                false,
            )
            .is_none()
        );
    }

    #[test]
    fn policy_docs_allowlist_is_exact() {
        assert!(is_content_scan_exempt("AGENTS.md"));
        assert!(is_content_scan_exempt("docs/EULA_COMPLIANCE.md"));
        assert!(is_content_scan_exempt("crates/vanilla-extract/src/eula_audit.rs"));

        assert!(!is_content_scan_exempt("THIRD_PARTY_NOTICES.md"));
        assert!(!is_content_scan_exempt("README.md"));
        assert!(!is_content_scan_exempt("coverage/blocks.toml"));
        assert!(!is_content_scan_exempt("crates/profiler/README.md"));
        assert!(!is_content_scan_exempt("xtask/src/coverage.rs"));
    }
}
