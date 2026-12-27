import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import './dist/main.js';

const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
assert.ok(code.includes('assert.equal(101, 101)'), 'unrelated barrel export should stay inlined');
assert.ok(
  code.includes('assert.equal(102, 102)'),
  'non-escaping typeof exports check should allow inlining',
);
