import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import './dist/main.js';

const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
assert.doesNotMatch(code, /UNUSED_(?:TAG|VERSION|LOG)|unreachable/);
for (const n of [10, 11]) assert.ok(code.includes(`assert.equal(${n}, ${n})`));
