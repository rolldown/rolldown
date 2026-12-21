import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';

globalThis.effects = [];
let reentryError = null;

const { readTarget, readAll } = await import('./dist/main.js');
assert.deepEqual(globalThis.effects, []);

globalThis.onF0 = () => {
  try {
    readTarget(1);
  } catch (error) {
    reentryError = error.name;
  }
};

assert.equal(readTarget(0), 0);
assert.equal(reentryError, 'TypeError');
assert.deepEqual(globalThis.effects, ['f0', 'f1', 'f2', 'f3']);
assert.deepEqual(readAll(), [0, 1, 2, 3, 4]);
assert.deepEqual(globalThis.effects, ['f0', 'f1', 'f2', 'f3']);

const distDir = join(import.meta.dirname, 'dist');
const countCalls = (code, pattern) => (code.match(pattern) ?? []).length;
const leafCallPattern = /(?<!function )\binit_f[0-3]\(/g;
const eagerCallPattern = /(?<!function )\beager_b\(/g;

if (existsSync(join(distDir, 'lib/b.js'))) {
  const barrel = readFileSync(join(distDir, 'lib/b.js'), 'utf8');
  assert.equal(countCalls(barrel, leafCallPattern), 4);
  for (let i = 0; i < 5; i += 1) {
    const target = readFileSync(join(distDir, `t${i}.js`), 'utf8');
    assert.equal(countCalls(target, leafCallPattern), 0);
    assert.equal(countCalls(target, eagerCallPattern), 1);
  }
} else {
  const main = readFileSync(join(distDir, 'main.js'), 'utf8');
  assert.equal(countCalls(main, leafCallPattern), 4);
  assert.equal(countCalls(main, eagerCallPattern), 5);
}

delete globalThis.effects;
delete globalThis.onF0;
