import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';

// `admin.js` shares `big2.js`, which keeps a chunk of its own. `route.js` imports `big3.js` from the chunk of `main`, so `main.js` is split into a facade and a chunk holding its modules, and `simple.js` and `big.js` merge into that chunk as in `shared_merged_into_split_entry`.
globalThis.events = [];
await import('./dist/main.js');
await globalThis.loadModeA();
await globalThis.loadModeB();
await globalThis.loadRoute();
await import('./dist/admin.js');

assert.deepStrictEqual(globalThis.events, [
  'editor kestrel simple+kestrel nival heath',
  'mode-a simple+kestrel kestrel',
  'mode-b kestrel',
  'route nival heath',
  'admin nival',
]);
const files = fs.readdirSync(path.join(import.meta.dirname, 'dist'));
assert.deepStrictEqual(files.filter((file) => file.endsWith('.js')).sort(), [
  'admin.js',
  'big2.js',
  'main.js',
  'main2.js',
  'mode-a.js',
  'mode-b.js',
  'rolldown-runtime.js',
  'route.js',
]);
