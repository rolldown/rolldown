import assert from 'node:assert';

globalThis.events = [];

await import('./dist/main.js');
const [direct, outer] = await globalThis.loaded;

assert.strictEqual(direct.direct, 'direct');
assert.strictEqual(outer.inner, 'inner');
assert.deepStrictEqual(globalThis.events, ['main', 'direct.cjs', 'inner.cjs']);
