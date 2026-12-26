import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';

// `page.js` loads `table.js` from the chunk of `main` with `import()`, so `main.js` is split into a facade and a chunk holding its modules. `shared.js` is under `maxSize`, and no move into that chunk is rejected, so it stays out of it. Merged into it, `shared.js` would bring the `import()` of `d.js` along, common-chunk merging would then move the chunk of `c.js` there too, and `a.js`, `c.js` and `d.js` would each need a facade.
globalThis.events = [];
globalThis.loads = [];
await import('./dist/main.js');
for (let i = 0; i < globalThis.loads.length; i++) await globalThis.loads[i];
await new Promise((resolve) => setTimeout(resolve, 0));

assert.deepStrictEqual(globalThis.events, [
  'table kestrel',
  'e',
  'b',
  'a nival',
  'd',
  'c',
  'shared',
  'main',
  'page',
  'd reads nival',
]);
const files = fs.readdirSync(path.join(import.meta.dirname, 'dist'));
assert.deepStrictEqual(files.filter((file) => file.endsWith('.js')).sort(), [
  'c.js',
  'main.js',
  'main2.js',
  'page.js',
  'rolldown-runtime.js',
  'table.js',
]);
