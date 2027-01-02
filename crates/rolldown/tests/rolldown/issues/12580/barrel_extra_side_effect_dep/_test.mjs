import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';

const distDir = join(import.meta.dirname, 'dist');
const aCode = readFileSync(join(distDir, 'a.cjs'), 'utf8');
assert.doesNotMatch(aCode, /require\(["']\.\/index\.cjs["']\)/);
assert.match(aCode, /require\(["']\.\/c\.cjs["']\)/);

function runOrder(script) {
  execFileSync(process.execPath, ['-e', script], {
    cwd: distDir,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
  });
}

runOrder(`
  const assert = require('node:assert/strict');
  const other = require('./other.cjs');
  assert.strictEqual(globalThis.cEffect, true);
  assert.strictEqual(other.getB(), 'b');
  const index = require('./index.cjs');
  assert.strictEqual(index.a, 'a');
  assert.strictEqual(index.b, 'b');
  assert.strictEqual(index.c, 'c');
  assert.strictEqual(index.getB(), 'b');
`);

runOrder(`
  const assert = require('node:assert/strict');
  const index = require('./index.cjs');
  assert.strictEqual(globalThis.cEffect, true);
  assert.strictEqual(index.a, 'a');
  assert.strictEqual(index.b, 'b');
  assert.strictEqual(index.c, 'c');
  assert.strictEqual(index.getB(), 'b');
  const other = require('./other.cjs');
  assert.strictEqual(other.getB(), 'b');
`);
