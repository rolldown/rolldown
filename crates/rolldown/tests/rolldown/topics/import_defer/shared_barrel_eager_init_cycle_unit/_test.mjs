import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';

globalThis.effects = [];
const { readFirst, readAll } = await import('./dist/main.js');
assert.deepEqual(globalThis.effects, []);
assert.equal(readFirst(), 0);
assert.deepEqual(globalThis.effects, [0, 1, 2]);
assert.deepEqual(readAll(), [0, 1, 2, 3, 4, 5, 6, 7, 8]);
assert.deepEqual(globalThis.effects, [0, 1, 2]);

const distDir = join(import.meta.dirname, 'dist');
const count = (code, pattern) => (code.match(pattern) ?? []).length;
const leafCalls = /(?<!function )\binit_f[0-2]\(/g;
const eagerBCalls = /(?<!function )\beager_b\(/g;
const eagerCCalls = /(?<!function )\beager_c\(/g;

if (existsSync(join(distDir, 'lib/b.js'))) {
  const bCode = readFileSync(join(distDir, 'lib/b.js'), 'utf8');
  const cCode = readFileSync(join(distDir, 'lib/c.js'), 'utf8');
  assert.equal(count(bCode, leafCalls), 2);
  assert.equal(count(bCode, eagerCCalls), 1);
  assert.equal(count(cCode, leafCalls), 1);
  assert.equal(count(cCode, eagerBCalls), 1);
} else {
  const main = readFileSync(join(distDir, 'main.js'), 'utf8');
  // 3 leaf calls total (f0, f1 inside eager_b; f2 inside eager_c) instead of 9 * 3 = 27.
  assert.equal(count(main, leafCalls), 3);
  assert.equal(count(main, eagerBCalls), 1);
  // 9 calls from t0..t8 + 1 back-edge call from eager_b.
  assert.equal(count(main, eagerCCalls), 10);
}

delete globalThis.effects;
