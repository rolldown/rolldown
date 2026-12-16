import assert from 'node:assert/strict';

await import('./dist/entry.js');

assert.deepEqual(globalThis.result, ['btn', { current: null }]);
