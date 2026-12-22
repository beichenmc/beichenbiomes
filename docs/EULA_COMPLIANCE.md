# Minecraft EULA & Intellectual Property Compliance

BeichenMC is an **unofficial** Rust implementation of the Minecraft: Java Edition server protocol and game mechanics, written in Rust with zero Mojang assets distributed in the repository. **NOT AN OFFICIAL MINECRAFT PRODUCT. NOT APPROVED BY OR ASSOCIATED WITH MOJANG OR MICROSOFT.**

## Core Compliance Principles

1. **Zero Mojang Assets Distributed in Git, Binaries, or Releases**
   - This repository, default/release `beichenmc` / `beichenmc-proxy` binaries, and compiled crates (`data`, `worldgen`, `loot`, `advancements`, `beichen-menu`, `beichen-world`, `beichen-player`, `replay-wasm`, `beichen-via`, `beichen-bedrock`) distribute **zero** Mojang-copyrighted game assets, JSON/NBT data tables, localization files (`en_us.json`), structure templates (`.nbt`), multi-version or Bedrock `mappings.bin.zlib` bundles, textures, sounds, JARs, BDS binaries, or bytecode.
   - All game data tables are **gitignored** and loaded at runtime via `OnceLock` from `./vanilla-data/` (configurable via `--data-dir <dir>` or `BEICHEN_DATA_DIR`, with local fallback to `crates/*/assets/` during development) after being extracted locally on the user's machine from an official Mojang Minecraft server JAR under the Minecraft EULA.

2. **Explicit EULA Acceptance Before Extraction & Server Startup**
   - **Local data extraction:** Running the local asset extractor requires explicit agreement to the [Minecraft End User License Agreement](https://aka.ms/MinecraftEULA):
     ```bash
     beichenmc --extract --accept-eula
     # or from source:
     cargo run -p beichen-vanilla-extract -- extract --accept-eula --out ./vanilla-data
     ```
     (Alternatively, set `BEICHEN_ACCEPT_EULA=1` or place `eula=true` in `eula.txt`; pass `--data-dir <dir>` or `--out <dir>` to target another directory.)
   - **Optional Bedrock crossplay mapping archive (`beichen-bedrock`, experimental/beta):** Operators testing the experimental Bedrock bridge generate the gitignored `./vanilla-data/bedrock/mappings.bin.zlib` archive locally under the Minecraft EULA from Mojang's official Bedrock Dedicated Server (BDS) release pinned in `versions/bedrock/<id>.toml` (SHA-256 verified):
     ```bash
     cargo run -p beichen-vanilla-extract -- extract-bedrock --accept-eula --out ./vanilla-data
     # or: cargo xtask extract-bedrock --accept-eula
     ```
   - **Optional multi-version proxy translation tables (`beichen-via`):** Native Minecraft 26.4 passthrough, Auth/Limbo, and Moderation work with `./vanilla-data/` alone. Operators who want bidirectional **Java 1.20–26.3** translation into 26.4 in `beichenmc-proxy` generate the gitignored `./vanilla-data/via/mappings.bin.zlib` table locally under the Minecraft EULA from user-supplied official server reports:
     ```bash
     python3 tools/via-gen/gen_mappings.py --accept-eula --out ./vanilla-data/via/mappings.bin.zlib
     ```
   - **Dedicated server runtime:** On first start, `beichenmc` checks for `eula.txt` next to `server.toml` / `server.properties`. If missing or not set to `eula=true`, the server writes a default `eula.txt` (`eula=false`) referencing `https://aka.ms/MinecraftEULA` and exits cleanly without opening network ports. Operators must set `eula=true` (or pass `--accept-eula` / `BEICHEN_ACCEPT_EULA=1` for automated deployments where EULA acceptance is managed externally). Once `eula.txt` is accepted, the server initializes runtime assets from `--data-dir` / `BEICHEN_DATA_DIR` / `./vanilla-data/` before opening sockets.

3. **Official Data Generator Only — No Decompiler Dependencies in Builds or CI**
   - `beichen-vanilla-extract` (and `beichenmc --extract`) downloads the official Mojang `server-<version>.jar` directly from Mojang's official release URL pinned in `versions/<version>.toml` (verified by SHA-1), invokes Mojang's official data generator (`net.minecraft.data.Main --all`), and writes structured data tables locally into gitignored `./vanilla-data/` (or `crates/*/assets/` only if `--crates-assets` is explicitly requested).
   - The extractor, build scripts, and CI workflows **never** download, invoke, or depend on any Java decompiler.
   - Gameplay behavior is verified through protocol conformance tests, unit/integration suites (`beichen-testkit`), and differential testing against running reference servers.

4. **Zero-Asset Source Builds & Prebuilt Binary Distribution**
   - Compiling from source (`cargo build`) requires **zero** Java and **zero** Mojang assets — all `build.rs` Mojang JSON/NBT embedding has been removed, and `worldgen-vanilla-aot` is an opt-in source feature (`--features vanilla-aot`, **off** by default in standard and release builds).
   - Default/release binaries and container images can therefore be distributed without bundling Mojang data, while loading user-extracted `./vanilla-data/` once into memory at startup.

## Automated Enforcement (`check-eula`)

Every commit, PR, and `cargo xtask precheck` runs:

```bash
cargo run -p beichen-vanilla-extract -- check-eula
# or: cargo xtask check-eula
```

This automated gate fails if:
- Any file under the gitignored Mojang asset directories (`vanilla-data/`, `crates/{data,loot,advancements,worldgen,beichen-world,beichen-menu,beichen-player}/assets/`, `crates/beichen-via/data/`, `crates/beichen-bedrock/data/`) is staged or tracked in git.
- Any `.nbt`, `.jar`, `.class`, `.ogg`, `.mcmeta`, `.mcpack`, `.mcworld`, `bedrock_server`, `bedrock_server.exe`, `en_us.json`, `mappings.bin.zlib`, `.vanilla*`, or decompiler archive is tracked in git.
- Public-facing documentation or build scripts claim verbatim asset copying or decompiled-source porting.

## What Contributors & AI Agents Must Never Commit

- Never `git add -f` any file under `crates/*/assets/` (except original BeichenMC-authored files in `crates/paper/assets/` and `crates/profiler/assets/`) or `crates/beichen-via/data/`.
- Never commit Mojang `.jar`, `.class`, `.nbt`, `en_us.json`, `mappings.bin.zlib`, loot tables, recipes, advancements, or worldgen JSON files.
- Never paste Mojang Java source code or Mojang JSON/NBT assets into source files, tests, docs, or commit messages.
- Never bypass or disable the runtime `eula.txt` gate or `check-eula` audit.
