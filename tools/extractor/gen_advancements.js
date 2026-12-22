// gen_advancements.js — regenerate `crates/advancements/assets/advancement` from a vanilla tree.
//
//   node tools/extractor/gen_advancements.js [vanillaDir]
//
// `vanillaDir` defaults to `.vanilla` (the active release). The tree must hold the data generator output
// (`generated/data/minecraft/advancement/**`, produced per `tools/vanilla-setup.md`).
//
// Copies byte-for-byte every `data/minecraft/advancement/**/*.json` file (the built-in advancement set of the
// server jar: story, nether, end, adventure, husbandry and the recipe unlocks) that `crates/advancements/build.rs`
// embeds. The managed directory is deleted first, so advancements that vanilla dropped do not linger.
const fs = require('fs');
const path = require('path');

const root = path.resolve(__dirname, '../..');
const vanilla = path.resolve(root, process.argv[2] || '.vanilla');
const src = path.join(vanilla, 'generated', 'data', 'minecraft', 'advancement');
const dst = path.join(root, 'crates/advancements/assets/advancement');

if (!fs.existsSync(src)) {
  console.error(`no generator output at ${src} (see tools/vanilla-setup.md)`);
  process.exit(1);
}

function copyTree(from, to) {
  fs.mkdirSync(to, { recursive: true });
  let n = 0;
  for (const e of fs.readdirSync(from, { withFileTypes: true }).sort((a, b) => (a.name < b.name ? -1 : 1))) {
    const s = path.join(from, e.name);
    const d = path.join(to, e.name);
    if (e.isDirectory()) n += copyTree(s, d);
    else if (e.isFile() && e.name.endsWith('.json')) {
      fs.copyFileSync(s, d);
      fs.chmodSync(d, 0o644); // generator output lands 0777 on this mount; keep the tree 0644
      n++;
    }
  }
  return n;
}

fs.rmSync(dst, { recursive: true, force: true });
console.log(`copied ${copyTree(src, dst)} advancement files to ${path.relative(root, dst)}`);
