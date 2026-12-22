#!/usr/bin/env node
// Regenerates beichen-player's entity metadata fixture from the extractor's
// entity_data.json (see tools/extractor/Extractor.java dumpEntityData).
//
// The fixture maps every entity registry type to its full synched-metadata
// layout as [(accessor index, serializer wire id), ...] in index order —
// the (index, wire-serializer-id) pairs `crates/beichen-player/src/entity/living.rs`
// (metadata_layout_tests) compares every ported mob's `metadata()` output
// against. Run after each extractor run / version bump:
//   node tools/extractor/gen_entity_fixture.js
//
// Output shape and formatting match the historical fixture exactly
// (sorted type keys, 1-space JSON indent, no trailing newline).
"use strict";
const fs = require("fs");
const path = require("path");

const root = path.join(__dirname, "..", "..");
const src = path.join(root, "crates", "data", "assets", "entity_data.json");
const dst = path.join(
  root,
  "crates", "beichen-player", "src", "entity", "fixtures", "entity_metadata.json"
);

const data = JSON.parse(fs.readFileSync(src, "utf8"));

/** Records of one entity class, deduped per class by the extractor. */
function accessorsOf(className) {
  const recs = data.accessors[className];
  if (!recs) throw new Error(`no accessor records for ${className}`);
  return recs;
}

const fixture = {};
for (const [name, chain] of Object.entries(data.types)) {
  // The type's layout is its class chain's accessors (root to leaf),
  // ordered by the id ClassTreeIdRegistry allocated.
  const rows = [];
  for (const cls of chain) {
    for (const r of accessorsOf(cls)) rows.push([r.id, r.serializer]);
  }
  rows.sort((a, b) => a[0] - b[0]);
  for (let i = 1; i < rows.length; i++) {
    if (rows[i][0] === rows[i - 1][0]) {
      throw new Error(`${name}: duplicate accessor id ${rows[i][0]}`);
    }
  }
  fixture[name] = rows;
}

const out = {};
for (const key of Object.keys(fixture).sort()) out[key] = fixture[key];
fs.writeFileSync(dst, JSON.stringify(out, null, 1));
console.log(`wrote ${dst} (${Object.keys(out).length} types)`);
