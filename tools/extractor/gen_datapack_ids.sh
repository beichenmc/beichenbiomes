#!/usr/bin/env bash
# Regenerates crates/data/assets/datapack_ids/*.txt (one vanilla id per line, read by mc_data::datapack_ids).
#
# Source: the 26.3 generator output under .vanilla/generated/data/minecraft (every <registry>/**/*.json).
# `recipe` is the oracle's learnable_recipes (VanillaCommandParseOracle: the non-special recipes
# offered by `/recipe`), read from the command-parse run's registries.json.
#
#   tools/extractor/gen_datapack_ids.sh [generated-data-dir] [registries.json]
set -euo pipefail
root=$(git rev-parse --show-toplevel)
vanilla=${1:-$root/.vanilla/generated/data/minecraft}
registries=${2:-$root/.local/parity/26.3/command-parse/registries.json}
out=$root/crates/data/assets/datapack_ids
mkdir -p "$out"

gen() { # gen <registry dir> <file stem>
  (cd "$vanilla" && find "$1" -name '*.json' | sed "s#^$1/##; s#\.json\$##" | LC_ALL=C sort | sed 's/^/minecraft:/') >"$out/$2.txt"
}
gen loot_table loot_table
gen predicate predicate
gen dialog dialog
gen worldgen/template_pool worldgen_template_pool
gen worldgen/feature worldgen_feature
python3 -c 'import json,sys; sys.stdout.write("".join(i+"\n" for i in json.load(open(sys.argv[1]))["learnable_recipes"]))' \
  "$registries" >"$out/recipe.txt"
wc -l "$out"/*.txt
