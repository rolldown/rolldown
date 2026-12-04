import assert from 'node:assert/strict';

await import('./dist/main.js');
assert.equal(globalThis.live, true);
assert.equal(globalThis.argument, 'live');
assert.equal(globalThis.details, undefined);
