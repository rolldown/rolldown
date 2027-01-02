import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';

const distDir = join(import.meta.dirname, 'dist');
const aCode = readFileSync(join(distDir, 'a.cjs'), 'utf8');
assert.doesNotMatch(aCode, /require\(["']\.\/index\.cjs["']\)/);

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
  const index = require('./index.cjs');
  assert.strictEqual(globalThis.sideEffect, true);
  assert.strictEqual(other.getB(), 'b');
  assert.strictEqual(index.a, 'a');
  assert.strictEqual(index.b, 'b');
  assert.strictEqual(index.getB(), 'b');
`);

runOrder(`
  const assert = require('node:assert/strict');
  const index = require('./index.cjs');
  const other = require('./other.cjs');
  assert.strictEqual(globalThis.sideEffect, true);
  assert.strictEqual(index.a, 'a');
  assert.strictEqual(index.b, 'b');
  assert.strictEqual(index.getB(), 'b');
  assert.strictEqual(other.getB(), 'b');
`);
