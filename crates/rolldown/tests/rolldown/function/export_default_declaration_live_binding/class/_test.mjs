import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';

const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
let lib;
if (globalThis.__configName === 'iife') {
  const ctx = {};
  runInNewContext(code, ctx);
  lib = ctx.lib;
} else {
  const exports = {};
  runInNewContext(code, { exports, module: { exports } });
  lib = exports;
}

assert.equal(new lib.default().v(), 1);
lib.reset();
assert.equal(new lib.default().v(), 2);
