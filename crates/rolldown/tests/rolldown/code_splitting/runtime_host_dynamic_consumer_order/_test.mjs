import assert from 'node:assert/strict';

// `x` runs the chunk of `lib.js` before it loads `a`, so the runtime can move into that chunk.
await import('./dist/x.js');
assert.deepEqual(globalThis.order, ['lib', 'x', 'setup', 'shared', 'a object']);
