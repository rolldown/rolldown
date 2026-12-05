import assert from 'node:assert';

const mod = await import('./dist/main.js');
assert.strictEqual(mod.value, 'ext');
