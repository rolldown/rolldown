import assert from 'node:assert';

await import('./dist/main.js');
assert.strictEqual(globalThis.__cycleTlaBackEdge.message, 'ready');
assert.deepStrictEqual(Object.keys(await globalThis.__cycleTlaBackEdge.lazy), ['message']);
