import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';

const dist = path.join(import.meta.dirname, 'dist');
const code = fs
  .readdirSync(dist)
  .filter((file) => file.endsWith('.js'))
  .map((file) => fs.readFileSync(path.join(dist, file), 'utf8'))
  .join('\n');
assert.ok(!code.includes('__commonJSMin('), 'mod.cjs must hoist');

// Both entries share one copy of the module.
const { a } = await import('./dist/entry-a.js');
const { b } = await import('./dist/entry-b.js');
assert.deepStrictEqual(a, ['shared', 1]);
assert.deepStrictEqual(b, ['shared', 2, 2]);
