// gen_loot.js — regenerate `crates/loot/assets` from a vanilla tree.
//
//   node tools/extractor/gen_loot.js [vanillaDir]
//
// `vanillaDir` defaults to `.vanilla` (the active release); `.vanilla-26.1.2`
// etc. reproduce the previous release's assets. The tree must hold the data
// generator output (`generated/data/minecraft/...`, produced per
// `tools/vanilla-setup.md`: `java -DbundlerMainClass=net.minecraft.data.Main
// -jar server-<id>.jar --all --output generated`) plus the unbundled server
// jar `versions/<id>/server-<id>.jar` and `libraries/`.
//
// Copies byte-for-byte the subset `crates/loot/build.rs` embeds:
//
//   data/minecraft/loot_table/blocks/**        -> assets/blocks/
//   data/minecraft/loot_table/entities/**      -> assets/entities/  (sheep colour subtables included)
//   data/minecraft/loot_table/gameplay/{fishing.json,fishing/**,
//     piglin_bartering.json,sniffer_digging.json} -> assets/gameplay/
//   data/minecraft/loot_table/shearing/**      -> assets/shearing/
//   data/minecraft/loot_table/harvest/{beehive,cave_vine,sweet_berry_bush}.json
//     -> assets/harvest/  (BuiltInLootTables.HARVEST_BEEHIVE, the cave-vine and
//     sweet-berry-bush berry harvests)
//   data/minecraft/loot_table/{charged_creeper,equipment,carve,brush,barrels}/**
//     -> assets/<same name>/  (creeper mob head, trial/camp equipment, pumpkin carve,
//     armadillo brush, abandoned-camp barrel)
//   data/minecraft/villager_trade/**           -> assets/trades/
//   data/minecraft/trade_set/**                -> assets/trade_sets/
//   data/minecraft/tags/villager_trade/**      -> assets/trade_tags/
//
// (The gameplay subset is every gameplay table the port evaluates or ships: the
// fishing family `minecraft:gameplay/fishing*`, piglin bartering, sniffer digging,
// the cat morning gift and hero_of_the_village gift tables, plus armadillo shed,
// chicken lay, panda sneeze and turtle grow. The last four have no Rust consumer
// yet; they are embedded so `LootTables::vanilla()` holds every 26.3 loot table.)
//
// Then derives the two non-JSON tables:
//
// - `assets/smelting.json` — input item -> smelting result item, from the
//   `smelting` recipe corpus (`data/minecraft/recipe/**`), item-tag
//   ingredients expanded to member ids (recursively; nested tags included).
//   Vanilla smelting results always have count 1, so `mc_loot`'s
//   `furnace_smelt` only needs the name pair (eval.rs `furnace_smelt`).
// - `assets/requires_correct_tool.txt` — block names whose
//   `BlockBehaviour.Properties` carry `requiresCorrectToolForDrops()`, dumped
//   from the live block registry by `RequiresCorrectToolDump.java` (compiled
//   and run here against the same server jar + libraries).
//
// The managed directories are deleted first, so files whose source table
// disappears from vanilla do not linger.
const { execFileSync } = require('child_process');
const fs = require('fs');
const path = require('path');

const root = path.resolve(__dirname, '../..');
const vanilla = path.resolve(root, process.argv[2] || '.vanilla');
const gen = path.join(vanilla, 'generated', 'data', 'minecraft');
const out = path.join(root, 'crates/loot/assets');

if (!fs.existsSync(gen)) {
  console.error(`no generator output at ${gen} (see tools/vanilla-setup.md)`);
  process.exit(1);
}

// --- copy the embedded subset -------------------------------------------

function copyTree(src, dst) {
  fs.mkdirSync(dst, { recursive: true });
  let n = 0;
  for (const e of fs.readdirSync(src, { withFileTypes: true }).sort((a, b) => (a.name < b.name ? -1 : 1))) {
    const s = path.join(src, e.name);
    const d = path.join(dst, e.name);
    if (e.isDirectory()) n += copyTree(s, d);
    else if (e.isFile()) {
      fs.copyFileSync(s, d);
      fs.chmodSync(d, 0o644); // generator output lands 0777 on this mount; keep the tree 0644
      n++;
    }
  }
  return n;
}

function replaceTree(src, dst) {
  fs.rmSync(dst, { recursive: true, force: true });
  return copyTree(src, dst);
}

let copied = 0;
copied += replaceTree(path.join(gen, 'loot_table/blocks'), path.join(out, 'blocks'));
copied += replaceTree(path.join(gen, 'loot_table/entities'), path.join(out, 'entities'));
copied += replaceTree(path.join(gen, 'loot_table/shearing'), path.join(out, 'shearing'));
copied += replaceTree(path.join(gen, 'loot_table/charged_creeper'), path.join(out, 'charged_creeper'));
copied += replaceTree(path.join(gen, 'loot_table/equipment'), path.join(out, 'equipment'));
copied += replaceTree(path.join(gen, 'loot_table/carve'), path.join(out, 'carve'));
copied += replaceTree(path.join(gen, 'loot_table/brush'), path.join(out, 'brush'));
copied += replaceTree(path.join(gen, 'loot_table/barrels'), path.join(out, 'barrels'));
copied += replaceTree(path.join(gen, 'villager_trade'), path.join(out, 'trades'));
copied += replaceTree(path.join(gen, 'trade_set'), path.join(out, 'trade_sets'));
copied += replaceTree(path.join(gen, 'tags/villager_trade'), path.join(out, 'trade_tags'));

// gameplay subset (see header)
const gameplaySrc = path.join(gen, 'loot_table/gameplay');
const gameplayDst = path.join(out, 'gameplay');
fs.rmSync(gameplayDst, { recursive: true, force: true });
fs.mkdirSync(gameplayDst, { recursive: true });
for (const rel of ['fishing.json', 'fishing', 'piglin_bartering.json', 'sniffer_digging.json', 'cat_morning_gift.json', 'hero_of_the_village', 'armadillo_shed.json', 'chicken_lay.json', 'panda_sneeze.json', 'turtle_grow.json']) {
  const s = path.join(gameplaySrc, rel);
  if (!fs.existsSync(s)) {
    console.error(`missing expected gameplay table ${s}`);
    process.exit(1);
  }
  copied += fs.statSync(s).isDirectory() ? copyTree(s, path.join(gameplayDst, rel)) : (fs.copyFileSync(s, path.join(gameplayDst, rel)), 1);
}

// harvest subset (see header): `BeehiveBlock.dropHoneycomb`'s table only.
const harvestSrc = path.join(gen, 'loot_table/harvest');
const harvestDst = path.join(out, 'harvest');
fs.rmSync(harvestDst, { recursive: true, force: true });
fs.mkdirSync(harvestDst, { recursive: true });
// `harvest/` tables other code evaluates: `BeehiveBlock.dropHoneycomb`, the cave-vine
// and sweet-berry-bush berry harvests (`gameplay/blocks.rs`).
for (const rel of ['beehive.json', 'cave_vine.json', 'sweet_berry_bush.json']) {
  const s = path.join(harvestSrc, rel);
  if (!fs.existsSync(s)) {
    console.error(`missing expected harvest table ${s}`);
    process.exit(1);
  }
  fs.copyFileSync(s, path.join(harvestDst, rel));
  copied += 1;
}

// --- smelting.json --------------------------------------------------------

const recipeDir = path.join(gen, 'recipe');
const dataRoot = path.join(vanilla, 'generated', 'data');

function expandTag(tag, seen = new Set()) {
  if (seen.has(tag)) return [];
  seen.add(tag);
  const [ns, name] = tag.includes(':') ? tag.split(':', 2) : ['minecraft', tag];
  const f = path.join(dataRoot, ns, 'tags/item', `${name}.json`);
  const values = JSON.parse(fs.readFileSync(f, 'utf8')).values;
  const out = [];
  for (const v of values) {
    const id = typeof v === 'string' ? v : v.id;
    if (id.startsWith('#')) out.push(...expandTag(id.slice(1), seen));
    else out.push(id);
  }
  return out;
}

function ingredientItems(ing) {
  if (typeof ing === 'string') {
    return ing.startsWith('#') ? expandTag(ing.slice(1)) : [ing];
  }
  if (Array.isArray(ing)) return ing.flatMap(ingredientItems);
  if (ing.item) return [ing.item];
  if (ing.tag) return expandTag(ing.tag);
  throw new Error(`unhandled ingredient ${JSON.stringify(ing)}`);
}

const smelt = new Map();
for (const f of fs.readdirSync(recipeDir).sort()) {
  if (!f.endsWith('.json')) continue;
  const j = JSON.parse(fs.readFileSync(path.join(recipeDir, f), 'utf8'));
  if (j.type !== 'minecraft:smelting' && j.type !== 'smelting') continue;
  const result = typeof j.result === 'string' ? j.result : j.result.id ?? j.result.item;
  if (j.result.count !== undefined && j.result.count !== 1) {
    throw new Error(`${f}: smelting result count ${j.result.count} != 1`);
  }
  for (const item of ingredientItems(j.ingredient)) {
    const prev = smelt.get(item);
    if (prev !== undefined && prev !== result) {
      throw new Error(`${f}: ${item} already smelts to ${prev}, not ${result}`);
    }
    smelt.set(item, result);
  }
}
const smeltLines = [...smelt.entries()].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
const smeltJson =
  '{\n' +
  smeltLines.map(([k, v], i) => `${JSON.stringify(k)}: ${JSON.stringify(v)}${i + 1 < smeltLines.length ? ',' : ''}`).join('\n') +
  '\n}\n';
fs.writeFileSync(path.join(out, 'smelting.json'), smeltJson);
fs.chmodSync(path.join(out, 'smelting.json'), 0o644);

// --- requires_correct_tool.txt ---------------------------------------------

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
const jar = path.join(vanilla, 'versions', version, `server-${version}.jar`);
if (!fs.existsSync(jar)) {
  console.error(`server jar not found: ${jar}`);
  process.exit(1);
}
const libs = [];
(function walkLibs(dir) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, e.name);
    if (e.isDirectory()) walkLibs(p);
    else if (e.name.endsWith('.jar')) libs.push(p);
  }
})(path.join(vanilla, 'libraries'));
const cp = [jar, ...libs].join(path.delimiter);
const classes = path.join(__dirname, '.classes');
fs.mkdirSync(classes, { recursive: true });
// JAVA_HOME selects the JDK (the vanilla 26.x server needs Java 25), same as run.sh.
const javac = process.env.JAVA_HOME ? path.join(process.env.JAVA_HOME, 'bin', 'javac') : 'javac';
const java = process.env.JAVA_HOME ? path.join(process.env.JAVA_HOME, 'bin', 'java') : 'java';
execFileSync(javac, ['-proc:none', '-nowarn', '-d', classes, '-cp', cp, path.join(__dirname, 'RequiresCorrectToolDump.java')], { stdio: 'inherit' });
const toolTxt = path.join(out, 'requires_correct_tool.txt');
execFileSync(java, ['-cp', `${cp}${path.delimiter}${classes}`, 'RequiresCorrectToolDump', toolTxt], {
  maxBuffer: 64 * 1024 * 1024,
  stdio: ['ignore', 'inherit', 'inherit'],
});
fs.chmodSync(toolTxt, 0o644);
const names = fs.readFileSync(toolTxt, 'utf8').trim().split('\n').filter((l) => l.length > 0);

console.log(`wrote ${copied} copied files, ${smeltLines.length} smelting rows, ${names.length} tool-required blocks (${version})`);
