// gen_recipes.js — build the recipe tables served by the port from the vanilla
// generated recipe corpus:
//   crates/beichen-menu/assets/recipes.json    (crafting_* and smithing_* rows,
//                                               served by recipes.rs)
//   crates/beichen-menu/assets/stonecutting.json ({ingredient, result, _id} rows,
//                                               served by stonecutting.rs)
//   crates/beichen-menu/assets/brewing.json    (`recipe/brewing/**` rows, the
//                                               BrewingRecipe table served by
//                                               brewing.rs)
//
// Every row is the corpus JSON verbatim plus `_id` (the recipe id
// `minecraft:<path under recipe/, without .json>`). Rows are sorted by id:
// vanilla `RecipeManager` keys are the same ids and lookups iterate a TreeMap,
// so the id order is the load order.
//
// Cooking recipes are built by `gen_cooking.js`.
//
// Usage: node tools/extractor/gen_recipes.js [recipe-corpus-dir] [out-dir]
const fs = require('fs');
const path = require('path');

const src = process.argv[2] || '.vanilla/generated/data/minecraft/recipe';
const outDir = process.argv[3] || 'crates/beichen-menu/assets';

const CRAFT_OR_SMITHING = /^minecraft:(crafting|smithing)_/;

// Every .json under `dir`, recursively, as paths relative to the corpus root.
function corpusJsonFiles(dir, rel = '') {
  const out = [];
  for (const f of fs.readdirSync(path.join(dir, rel)).sort()) {
    const r = path.join(rel, f);
    const p = path.join(dir, r);
    if (fs.statSync(p).isDirectory()) out.push(...corpusJsonFiles(dir, r));
    else if (f.endsWith('.json')) out.push(r);
  }
  return out;
}

const recipes = [];
const stonecutting = [];
const brewing = [];
for (const rel of corpusJsonFiles(src)) {
  const j = JSON.parse(fs.readFileSync(path.join(src, rel), 'utf8'));
  const id = 'minecraft:' + rel.split(path.sep).join('/').replace(/\.json$/, '');
  if (j.type === 'minecraft:brewing') {
    brewing.push(Object.assign({}, j, { _id: id }));
    continue;
  }
  if (j.type === 'minecraft:stonecutting') {
    stonecutting.push({ ingredient: j.ingredient, result: j.result, _id: id });
    continue;
  }
  if (!CRAFT_OR_SMITHING.test(j.type)) continue;
  recipes.push(Object.assign({}, j, { _id: id }));
}
const byId = (a, b) => (a._id < b._id ? -1 : a._id > b._id ? 1 : 0);
recipes.sort(byId);
stonecutting.sort(byId);
brewing.sort(byId);
fs.writeFileSync(path.join(outDir, 'recipes.json'), JSON.stringify(recipes) + '\n');
fs.writeFileSync(path.join(outDir, 'stonecutting.json'), JSON.stringify(stonecutting));
fs.writeFileSync(path.join(outDir, 'brewing.json'), JSON.stringify(brewing) + '\n');
console.log(
  `wrote ${recipes.length} crafting/smithing, ${stonecutting.length} stonecutting, ${brewing.length} brewing recipes`
);
