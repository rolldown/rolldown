import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';

// `q.js` has an export that `main` does not export, so it stays out of the chunk of `main`; merging `x.js` would then make that chunk and the chunk of `q.js` import each other. No other chunk imports the chunk of `main`, so `main.js` is not split, and the small `p.js` stays out of it.
globalThis.events = [];
const main = await import('./dist/main.js');
await globalThis.loadA();
await globalThis.loadB();

assert.strictEqual(main.version, 1);
assert.deepStrictEqual(globalThis.events, ['x kestrel', 'p', 'editor q', 'a', 'b q']);
const files = fs.readdirSync(path.join(import.meta.dirname, 'dist'));
assert.deepStrictEqual(files.filter((file) => file.endsWith('.js')).sort(), [
  'a.js',
  'b.js',
  'main.js',
  'rolldown-runtime.js',
  'x.js',
]);
