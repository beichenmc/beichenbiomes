#!/usr/bin/env bash
# Regenerates crates/data/assets/command_roots.txt (one vanilla root literal per line, read by mc_data::command_roots).
#
# Source: the 26.3 command report under .vanilla/generated/reports/commands.json (its `children` keys are the root
# literals, aliases such as `tp` included). The same report command_tree_parity and command_tree_audit diff against.
#
#   tools/extractor/gen_command_roots.sh [commands.json]
set -euo pipefail
root=$(git rev-parse --show-toplevel)
report=${1:-$root/.vanilla/generated/reports/commands.json}
out=$root/crates/data/assets/command_roots.txt

python3 -c 'import json,sys; sys.stdout.write("".join(k+"\n" for k in sorted(json.load(open(sys.argv[1]))["children"])))' \
  "$report" >"$out"
wc -l "$out"
