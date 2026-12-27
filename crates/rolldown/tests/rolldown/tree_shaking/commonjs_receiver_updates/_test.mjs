import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import './dist/main.js';

const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
assert.doesNotMatch(code, /unused (?:values|helper|star|installer|replacement)/);
for (const n of [10, 11, 12, 14, 15, 16, 17, 18, 19])
  assert.ok(code.includes(`assert.equal(${n}, ${n})`));
