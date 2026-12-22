# BeichenBiomes

**Native Rust 3D & 2D seed viewer, Vulkan GPU seed finder, and scriptable CLI for exact Minecraft: Java Edition 26.4 world generation.**

<p>
  <a href="https://beichen.uhce.top/biomes">Download Page</a> ·
  <a href="https://github.com/beichenmc/beichenbiomes/releases">GitHub Releases</a> ·
  <a href="https://beichen.uhce.top">BeichenMC Engine</a> ·
  <a href="LICENSE">GPL-3.0 License</a>
</p>

---

## Highlights

- **100% Exact Vanilla 26.4 Compatibility** — Powered directly by BeichenMC's `mc-worldgen` engine (real 5D biome hypercube, terrain splines, aquifers, carvers, ravines, Jigsaw NBT structures, ores, and vegetation). Every seed works identically in stock Minecraft: Java Edition 26.4.
- **Live OpenGL 3.3 3D Voxel World** — Real decorated chunks streamed around the camera with Orbit & Free-Fly spectator controls, an interactive **Y-Cut cave slicer** (`-64` to `320`) for underground caves/ancient cities/ores, live biome minimap with FOV cone, and automatic offline loading of your local Minecraft 26.4 block textures.
- **Infinite 2D Map** — Shaded biomes, flat biomes, heightmap, continentalness, temperature, humidity, slime chunks, worldborder overlay, structure pins, and double-click to drop straight into 3D at that coordinate.
- **Vulkan Compute GPU Seed Finder** — Filters **1.5M–2.2M seeds/s** on discrete Vulkan GPUs (reproducing exact 46-octave vanilla climate noise in WGSL) with exact CPU verification and automatic multi-core CPU fallback when no hardware Vulkan GPU is present.
- **Scriptable CLI (`beichenbiomes-cli`)** — Query biomes/structures as JSON, search seeds with filter presets, export headless 2D & 3D PNG renders, and scan/browse optional remote Seed Bank servers.
- **Windows & Linux Native** — Standalone x86_64 binaries for Windows 10/11 and Linux (X11 & Wayland), with zero external runtime dependencies beyond OpenGL 3.3 (and optional Vulkan).
- **Bilingual UI (`EN | ES`)** — Auto-detects system language on first run and switches instantly between English and Español via the titlebar toggle.
- **Built-In Auto-Updater** — Silently checks for new releases (`https://beichen.uhce.top/biomes/latest.json` with automatic GitHub Releases fallback), streams downloads with live progress, verifies SHA-256 digests, and atomically replaces & relaunches the binary on Windows and Linux (`BEICHEN_NO_UPDATE_CHECK=1` disables).

---

## Minecraft EULA Compliance (Zero Mojang Assets)

BeichenBiomes ships **zero Mojang assets** in source or binary releases.

On first launch, BeichenBiomes opens a guided setup card where you can either:
1. **Accept the Minecraft EULA** (`https://aka.ms/MinecraftEULA`) and click **Download & Extract MC 26.4.1 Data** (extracts official data locally once into `%LOCALAPPDATA%\BeichenBiomes\vanilla-data` on Windows or `~/.local/share/BeichenBiomes/vanilla-data` on Linux; requires JDK 25+), **or**
2. **Drag & drop an existing `vanilla-data` folder** onto the window (or place `vanilla-data/` next to the executable, or set `BEICHEN_DATA_DIR`).

Official block textures are also never redistributed: BeichenBiomes automatically detects a locally installed Minecraft 26.4 `client.jar` (official launcher, PrismLauncher, MultiMC, Modrinth App) or lets you drag & drop any local `.jar` onto the window, falling back to a built-in CC0 procedural atlas.

---

## Controls

| Input | Action |
|---|---|
| `F3` or `2` | Toggle between **3D World** and **2D Map** |
| Left Drag | Orbit / Look (3D) · Pan (2D) |
| Right / Middle Drag | Pan ground focus (3D) |
| Scroll | Zoom / Adjust fly speed |
| `W A S D` + `Space` / `Shift` | Fly through terrain & caves (`Ctrl` for 3× boost) |
| `F` | Switch Orbit ↔ Free-Fly camera |
| `M` | Toggle 3D corner minimap (click minimap to teleport) |
| Double-click (2D) | Jump straight into 3D at that location |

---

## Building from Source

Requires Rust 1.98+ (edition 2024).

### Linux (Debian / Ubuntu / Fedora / Arch)

```bash
# Optional system headers for X11/Wayland build:
# Debian/Ubuntu: sudo apt install libx11-dev libwayland-dev libxkbcommon-dev pkg-config

# Build both the GUI (`beichenbiomes`) and CLI (`beichenbiomes-cli`)
cargo build --release --bin beichenbiomes --bin beichenbiomes-cli --features beichen-seedmap/gpu,beichen-seedmap/bank

# Extract local Minecraft 26.4.1 runtime data once (requires JDK 25+)
cargo run --release -p beichen-vanilla-extract -- extract --accept-eula --out ~/.local/share/BeichenBiomes/vanilla-data

# Launch BeichenBiomes
./target/release/beichenbiomes
```

### Windows (x86_64)

```powershell
cargo build --release --bin beichenbiomes --bin beichenbiomes-cli --features beichen-seedmap/gpu,beichen-seedmap/bank
.\target\release\beichenbiomes.exe
```

### CLI Quickstart

```bash
# List detected CPU / Vulkan GPU backends
beichenbiomes-cli devices

# Inspect biome & structure metrics for a seed
beichenbiomes-cli info --seed 20260930 --radius 1500 --json

# Search for Vanilla 26.4 seeds using Vulkan GPU (auto-falls back to CPU)
beichenbiomes-cli search --preset auto_uhc --radius 1500 --count 5 --backend auto

# Export headless 2D biome map & 3D voxel render
beichenbiomes-cli render --seed 20260930 --radius 1500 --structures --border 1500 --out map.png
beichenbiomes-cli render3d --seed 20260930 --x 0 --z 0 --chunks 6 --out world3d.png
```

---

## License

BeichenBiomes is licensed under the **GNU General Public License v3.0 (GPL-3.0-only)** — see [`LICENSE`](LICENSE).

Included BeichenMC core worldgen and data crates originate from the MIT-licensed [`beichenmc`](https://github.com/beichenmc/beichenmc) project and are redistributed here under the terms of the GPLv3 (see [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md)).

*Not an official Minecraft product. Not approved by or associated with Mojang or Microsoft.*
