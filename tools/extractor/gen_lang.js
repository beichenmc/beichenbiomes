// gen_lang.js — build `crates/data/assets/en_us.json` from a vanilla tree.
//
//   node tools/extractor/gen_lang.js [vanillaDir] [outFile]
//
// `vanillaDir` defaults to `.vanilla` (the active release). The lang file is
// read from the unbundled server jar `versions/<id>/server-<id>.jar`
// (`assets/minecraft/lang/en_us.json`), the default dedicated-server language table.
// `deprecated.json` is applied on top: `removed` keys are
// dropped, and each `renamed` entry moves its value to the new key (so `commands.setworldspawn.success.new`
// is served as `commands.setworldspawn.success`, the key the server and client both send and look up).
//
// The table must come from the release the data crate was generated from, so
// the script refuses a tree whose release id differs from
// `crates/data/assets/meta.json` (the same guard the extractor applies to the
// other assets). To regenerate for another release, point at its tree and
// bump `meta.json` in the same change.
//
// Output: one compact JSON object, keys sorted (byte order), values verbatim.
// `crates/data/build.rs` sorts again, so the order here only keeps the file
// diffable.
const { execFileSync } = require('child_process');
const fs = require('fs');
const path = require('path');

const root = path.resolve(__dirname, '../..');
const vanilla = path.resolve(root, process.argv[2] || '.vanilla');
const out = path.resolve(root, process.argv[3] || 'crates/data/assets/en_us.json');

// A staged tree may lack the root version.json (it is written by `version fetch`);
// fall back to the bundled copy under src/, then to the single versions/<id>/ dir.
function releaseId(dir) {
  for (const candidate of ['version.json', path.join('src', 'version.json')]) {
    const file = path.join(dir, candidate);
    if (fs.existsSync(file)) return JSON.parse(fs.readFileSync(file, 'utf8')).id;
  }
  const versions = fs.readdirSync(path.join(dir, 'versions'));
  if (versions.length !== 1) throw new Error(`cannot pick a release id from ${dir}: ${versions}`);
  return versions[0];
}

const version = releaseId(vanilla);
const meta = JSON.parse(fs.readFileSync(path.join(root, 'crates/data/assets/meta.json'), 'utf8'));
if (version !== meta.id) {
  console.error(`release mismatch: ${vanilla} is ${version}, crates/data is ${meta.id}`);
  process.exit(1);
}

const jar = path.join(vanilla, 'versions', version, `server-${version}.jar`);
const raw = execFileSync('unzip', ['-p', jar, 'assets/minecraft/lang/en_us.json'], {
  maxBuffer: 64 * 1024 * 1024,
}).toString('utf8');
const src = JSON.parse(raw);
// Apply deprecated translation removals and renames in order.
const deprecated = JSON.parse(
  execFileSync('unzip', ['-p', jar, 'assets/minecraft/lang/deprecated.json'], { maxBuffer: 64 * 1024 * 1024 }).toString('utf8'),
);
for (const key of deprecated.removed) delete src[key];
for (const [from, to] of Object.entries(deprecated.renamed)) {
  const value = src[from];
  delete src[from];
  if (value === undefined) {
    console.warn(`missing translation key for rename: ${from}`);
    delete src[to];
  } else {
    src[to] = value;
  }
}

const sorted = {};
for (const k of Object.keys(src).sort()) sorted[k] = src[k];
fs.writeFileSync(out, JSON.stringify(sorted) + '\n');
console.log(`wrote ${Object.keys(sorted).length} keys (${version}) to ${path.relative(root, out)}`);
