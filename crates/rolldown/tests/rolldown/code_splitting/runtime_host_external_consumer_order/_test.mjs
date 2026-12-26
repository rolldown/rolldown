import assert from 'node:assert/strict';

// `a` imports the external `setup` before the chunk of `lib.js`, so the runtime must not move into
// that chunk.
await import('./dist/a.js');
assert.deepEqual(globalThis.order, ['setup', 'lib', 'shared', 'a object']);
