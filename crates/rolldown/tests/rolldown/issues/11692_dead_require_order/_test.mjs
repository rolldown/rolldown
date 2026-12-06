import assert from 'node:assert/strict';
import fs from 'node:fs';

globalThis.__issue11692RequireOrder = [];
await import('./dist/main.js');

assert.deepEqual(globalThis.__issue11692RequireOrder, ['a', 'u', 'U']);

const code = fs.readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
assert.ok(code.includes('init_u'), `expected u.js to stay wrapped:\n${code}`);
