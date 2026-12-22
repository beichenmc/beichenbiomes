# Third-Party Notices

BeichenBiomes is distributed as a combined work under the **GNU General Public License v3.0** (`LICENSE`).

## Included BeichenMC Core Crates (MIT License)

The crates under `crates/` (`mc-data`, `mc-loot`, `mc-nbt`, `mc-physics`, `mc-protocol`, `mc-random`, `mc-rules`, `mc-world`, `mc-worldgen`, `worldgen-vanilla-aot`, `beichen-fault`, `beichen-profiler`, `beichen-replay`, `beichen-world`, `beichen-vanilla-extract`, and `beichen-seedmap`) originate from the [BeichenMC](https://github.com/beichenmc/beichenmc) project:

> Copyright (c) 2026 BeichenMC Contributors
>
> Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.

## Procedural Block Texture Fallback (CC0-1.0)

The built-in procedural fallback texture atlas in `crates/beichen-seedmap/src/atlas.rs` is original pixel art dedicated to the public domain (CC0-1.0). Official Minecraft textures are never bundled or redistributed; users may optionally load them locally at runtime from their own licensed Minecraft installation.

## Rust Crate Dependencies

Direct and transitive Rust crate dependencies are fetched from crates.io under their respective permissive licenses (MIT / Apache-2.0 / BSD / Zlib / ISC / Unicode-3.0). See `Cargo.lock` for exact versions.
