import assert from 'node:assert/strict';

// `a` loads the entry chunk of `lib.js` through `shared.js`, so the runtime must not move into that
// chunk.
await import('./dist/a.js');
assert.deepEqual(globalThis.order, ['setup', 'lib', 'shared', 'a object']);
