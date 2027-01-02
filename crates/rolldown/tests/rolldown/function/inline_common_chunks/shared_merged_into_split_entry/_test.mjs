import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';

// `route.js` imports `big2.js` from the chunk of `main`. Only `main` loads `route.js`, so `main.js` keeps its modules and needs no facade under strict execution order. `simple.js` is under `maxSize` but merges into that chunk as well: while it has a chunk of its own, merging `big.js` would make that chunk and the chunk of `main` import each other, and `big.js` would keep a file of its own.
globalThis.events = [];
await import('./dist/main.js');
await globalThis.loadModeA();
await globalThis.loadModeB();
await globalThis.loadRoute();

assert.deepStrictEqual(globalThis.events, [
  'editor kestrel simple+kestrel nival',
  'mode-a simple+kestrel kestrel',
  'mode-b kestrel',
  'route nival',
]);
const files = fs.readdirSync(path.join(import.meta.dirname, 'dist'));
assert.deepStrictEqual(files.filter((file) => file.endsWith('.js')).sort(), [
  'main.js',
  'mode-a.js',
  'mode-b.js',
  'rolldown-runtime.js',
  'route.js',
]);
