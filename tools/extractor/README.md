# Vanilla data extractor helpers for `beichen-vanilla-extract`.
#
# Preferred entry point (EULA-gated, extracts all 7 asset groups into gitignored
# `./vanilla-data/` or `crates/*/assets/` directories without requiring Node.js):
#
#   cargo run -p beichen-vanilla-extract -- extract --accept-eula
#
# `Extractor.java` is a Java 25 helper compiled against the official Mojang
# server jar plus its bundled libraries:
#
#   javac -cp <server jar>;<libraries/**/*.jar> Extractor.java
#   java  -cp <same>;. Extractor <outDir>
#
# It bootstraps the server's registry/tag pipeline
# (`SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();` + `WorldLoader.load`
# + `ReloadableServerResources.loadResources`) so every dump matches the official
# server data format.
#
# Outputs (compact JSON, gitignored): `meta.json`, `blocks.json`, `items.json`,
# `entities.json`, `entity_data.json`, `entity_events.json`,
# `synced_registries.json`, `tags.json`.
# The official data generator reports `reports/registries.json` and
# `reports/packets.json` are staged alongside them.
#
# Ordering rules:
#
# - Synchronized registry send order = `RegistryDataLoader.SYNCHRONIZED_REGISTRIES`
#   source order (`RegistrySynchronization.packRegistries` iterates that list).
# - Entry order within a synchronized registry = registration order of
#   `RegistryDataLoader.load`, sorted by `ResourceKey`; `Identifier.compareTo` sorts by
#   path first, then namespace.
# - Entries are packed with each registry's network codec over NbtOps exactly
#   like `SynchronizeRegistriesTask.sendRegistries`, with no negotiated known
#   packs (so every entry carries its payload).
# - Tags cover exactly the registries `TagNetworkSerialization
#   .serializeTagsToNetwork` covers (`networkSafeRegistries`: synchronized +
#   static registries with non-empty tags); tag element order is the vanilla
#   bound-holder order (`serializeToNetwork` iteration), tag names sorted for
#   determinism (wire order of the tag map itself is unspecified — vanilla uses
#   a HashMap and `writeMap`).
# - Item default components use the same encoding as the vanilla data generator
#   (`RegistryComponentsReport`: `DataComponentPatch` built from the item's
#   `DataComponentMap`, encoded with `DataComponentPatch.CODEC` over the
#   composite registry access), emitted as SNBT strings.
#
# `assets/en_us.json` (the lang table behind `mc_data::lang::en_us`) is not part
# of `Extractor.java`. `gen_lang.js` reads it from the release's unbundled server
# jar, and refuses a tree whose release id differs from `assets/meta.json`:
#
#   node tools/extractor/gen_lang.js <vanillaDir>
#
# Run it whenever `meta.json` changes release, from the tree of that release.

# `crates/loot/assets` (the `mc-loot` embedded tables) is not part of
# `Extractor.java` either. `gen_loot.js` regenerates the whole directory from
# the tree's data generator output (`generated/data/minecraft/...`):
#
#   node tools/extractor/gen_loot.js <vanillaDir>
#
# It stages the subset `crates/loot/build.rs` embeds into gitignored `crates/loot/assets/` —
# `loot_table/{blocks,entities,shearing}/**`, the gameplay tables the port
# evaluates (`fishing*`, `piglin_bartering`, `sniffer_digging`),
# `villager_trade/**`, `trade_set/**`, `tags/villager_trade/**` — then derives
# the two non-JSON tables:
#
# - `smelting.json`: the `smelting` recipe corpus with item-tag ingredients
#   expanded to member ids (recursively).
# - `requires_correct_tool.txt`: the blocks whose
#   `BlockBehaviour.Properties` carry `requiresCorrectToolForDrops()`, dumped
#   from the live block registry by `RequiresCorrectToolDump.java` (compiled
#   and run here against the tree's server jar + libraries). Reading the live
#   registered block states directly guarantees every stair/slab/wall/copper/color
#   variant stays accurate and never drifts.
#
# The managed directories are deleted first, so tables that disappear from
# vanilla do not linger. Reproduce the previous release with its tree, e.g.
# `node tools/extractor/gen_loot.js .vanilla-26.1.2`.
