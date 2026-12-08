import assert from 'node:assert/strict';

await import('./dist/main.js');

assert.deepEqual(globalThis.__order.slice(0, 2), ['read', 'shared']);
