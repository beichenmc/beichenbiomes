// gen_cooking.js — build two tables from the vanilla 26.3 generated data:
//
//   crates/beichen-menu/assets/cooking.json  cooking recipes
//   crates/beichen-menu/assets/fuel.json     furnace fuel (`COOKING_FUEL`)
//
// Cooking filter: the four cooking recipe types (`AbstractCookingRecipe`
// subclasses — smelting/blasting/smoking/campfire_cooking), sorted by recipe
// id (vanilla `RecipeManager` keys are `minecraft:<filename stem>` and lookups
// iterate a TreeMap, so the id order is the load order).
//
// Each cooking row: `{type, cookingtime, experience, ingredient, result,
// category, group, _id}` — the fields `AbstractCookingRecipe` reads plus the
// recipe-book metadata (`CookingBookInfo.category`, `Recipe.group`) the display
// entries and the group ids of `RecipeManager.unpackRecipeInfo` are built from.
//
// Fuel: resolve the item's `minecraft:cooking_fuel` component through
// `ResolvableInt` / `ResolvableFloat`. The component is read from
// `.vanilla/generated/reports/.../components/item/*.json`, and each reference
// is evaluated in two furnace modes: normal, and `minecraft:block/fast_cooking`
// (smoker and blast furnace, `predicate/block/fast_cooking.json`). The
// evaluator supports only the node types the closure uses (literal, reference,
// `minecraft:conditional`, `minecraft:div`) and throws on anything else.
//
// Stonecutting rows are built by `gen_recipes.js`, not this script.
//
// Usage: node tools/extractor/gen_cooking.js [.vanilla-generated-recipe-dir]
const fs = require('fs');
const path = require('path');

const DATA = '.vanilla/generated/data/minecraft/';
const REPORTS = '.vanilla/generated/reports/minecraft/components/item/';
const src = process.argv[2] || DATA + 'recipe';
const out = 'crates/beichen-menu/assets/cooking.json';
const outFuel = 'crates/beichen-menu/assets/fuel.json';

const KINDS = new Set([
  'minecraft:smelting',
  'minecraft:blasting',
  'minecraft:smoking',
  'minecraft:campfire_cooking',
]);

const rows = [];
for (const f of fs.readdirSync(src).sort()) {
  if (!f.endsWith('.json')) continue;
  const j = JSON.parse(fs.readFileSync(path.join(src, f), 'utf8'));
  const id = 'minecraft:' + f.replace(/\.json$/, '');
  if (!KINDS.has(j.type)) continue;
  rows.push({
    type: j.type,
    cookingtime: j.cookingtime,
    experience: j.experience,
    ingredient: j.ingredient,
    result: j.result,
    // `CookingBookInfo.category` defaults to MISC.
    category: j.category || 'misc',
    // `Recipe.BookInfo.group` defaults to "".
    group: j.group || '',
    _id: id,
  });
}
rows.sort((a, b) => (a._id < b._id ? -1 : a._id > b._id ? 1 : 0));
fs.writeFileSync(out, JSON.stringify(rows));
console.log(`wrote ${rows.length} cooking recipes`);

// ---- fuel -------------------------------------------------------------------

const fastPred = JSON.parse(fs.readFileSync(DATA + 'predicate/block/fast_cooking.json', 'utf8'));
if (fastPred.type !== 'minecraft:match_block') {
  throw new Error(`fast_cooking predicate is ${fastPred.type}, expected match_block`);
}
const FAST_CONDITION = 'minecraft:block/fast_cooking';

// Evaluates a `ContextIntProvider` / `ContextFloatProvider` node. `fast` is
// the `fast_cooking` block match; `isInt` selects integer division truncating toward zero.
function evalProvider(kind, node, fast, isInt) {
  if (typeof node === 'number') return node;
  if (typeof node === 'string') {
    const m = /^minecraft:(.+)$/.exec(node);
    if (!m) throw new Error(`unsupported provider reference ${node}`);
    const file = path.join(DATA, kind, m[1] + '.json');
    return evalProvider(kind, JSON.parse(fs.readFileSync(file, 'utf8')), fast, isInt);
  }
  if (node.type === 'minecraft:conditional') {
    if (node.condition !== FAST_CONDITION) throw new Error(`unsupported condition ${node.condition}`);
    return evalProvider(kind, fast ? node.on_true : node.on_false, fast, isInt);
  }
  if (node.type === 'minecraft:div') {
    const l = evalProvider(kind, node.left, fast, isInt);
    const r = evalProvider(kind, node.right, fast, isInt);
    return isInt ? Math.trunc(l / r) : l / r;
  }
  throw new Error(`unsupported provider type ${node.type}`);
}

const fuel = [];
for (const f of fs.readdirSync(REPORTS).sort()) {
  if (!f.endsWith('.json')) continue;
  const report = JSON.parse(fs.readFileSync(path.join(REPORTS, f), 'utf8'));
  const cf = report.components && report.components['minecraft:cooking_fuel'];
  if (cf === undefined) continue;
  fuel.push({
    item: 'minecraft:' + f.replace(/\.json$/, ''),
    burn_time: evalProvider('context_int_provider', cf.burn_time, false, true),
    fast_burn_time: evalProvider('context_int_provider', cf.burn_time, true, true),
    speed_multiplier: evalProvider('context_float_provider', cf.speed_multiplier, false, false),
    fast_speed_multiplier: evalProvider('context_float_provider', cf.speed_multiplier, true, false),
  });
}
fs.writeFileSync(
  outFuel,
  JSON.stringify({ fast_cooking_blocks: fastPred.blocks, fuel }),
);
console.log(`wrote ${fuel.length} fuel items`);
