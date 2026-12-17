import assert from 'node:assert/strict';

const mod = await import('./dist/entry.js');
const { a, b } = mod.default ?? mod;

// `a.mjs` runs before `b.mjs` sets `globalThis.answer`, as in Node.
assert.deepEqual([a, b], [0, 42]);
