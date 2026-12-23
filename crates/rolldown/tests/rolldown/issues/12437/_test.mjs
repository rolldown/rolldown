import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import './dist/main.js';

const code = fs.readFileSync(path.resolve(import.meta.dirname, './dist/main.js'), 'utf-8');

for (const marker of [
  'CONTROL_UNFOLDED_STATIC',
  'CONTROL_UNFOLDED_NAMED',
  'CONTROL_UNFOLDED_NS_DEFAULT',
  'CONTROL_UNFOLDED_BARREL',
  'CONTROL_UNFOLDED_NON_NODE_ESM_DEFAULT',
  'CONTROL_UNFOLDED_NON_NODE_ESM_REEXPORT_DEFAULT',
]) {
  assert.ok(!code.includes(marker), `Expected control constant to stay inlined: ${marker}`);
}
