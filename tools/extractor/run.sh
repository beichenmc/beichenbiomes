#!/usr/bin/env bash
# Compiles and runs the vanilla data extractor (Linux/macOS).
# Usage: [VANILLA_DIR=.vanilla-26.3] [JAVA_HOME=/path/to/jdk-25] \
#          tools/extractor/run.sh [outDir]   (default: crates/data/assets)
# VANILLA_DIR names a vanilla tree (default `.vanilla`, the active release). Its
# version.json gives the release id, so the server jar follows the tree; a tree
# staged without a root version.json (e.g. `.vanilla-26.3`) is read from
# src/version.json, else from its single versions/<id>/ directory.
# JAVA_HOME selects the JDK (`javac`/`java` from PATH otherwise); the vanilla
# 26.x server needs Java 25.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
VANILLA_DIR="${VANILLA_DIR:-.vanilla}"
case "$VANILLA_DIR" in
  /*) VANILLA="$VANILLA_DIR" ;;
  *) VANILLA="$ROOT/$VANILLA_DIR" ;;
esac
ID="$(python3 - "$VANILLA" <<'PY'
import json, os, sys
root = sys.argv[1]
for candidate in ("version.json", "src/version.json"):
    path = os.path.join(root, candidate)
    if os.path.exists(path):
        print(json.load(open(path))["id"])
        raise SystemExit(0)
versions = sorted(os.listdir(os.path.join(root, "versions")))
if len(versions) != 1:
    raise SystemExit(f"cannot pick a release id from {root}: {versions}")
print(versions[0])
PY
)"
SERVER_JAR="$VANILLA/versions/$ID/server-$ID.jar"
LIBS="$VANILLA/libraries"
CLASSES="$(cd "$(dirname "$0")" && pwd)/.classes"
OUT="${1:-crates/data/assets}"

[ -f "$SERVER_JAR" ] || { echo "server jar not found: $SERVER_JAR" >&2; exit 1; }
mkdir -p "$CLASSES" "$ROOT/$OUT"

CP="$SERVER_JAR"
while IFS= read -r jar; do
  CP="$CP:$jar"
done < <(find "$LIBS" -name '*.jar')
"${JAVA_HOME:+$JAVA_HOME/bin/}javac" -proc:none -nowarn -d "$CLASSES" -cp "$CP" \
  "$(dirname "$0")/Extractor.java" "$(dirname "$0")/VanillaBootstrap.java"
"${JAVA_HOME:+$JAVA_HOME/bin/}java" -Xmx2g -cp "$CP:$CLASSES" Extractor "$ROOT/$OUT"
