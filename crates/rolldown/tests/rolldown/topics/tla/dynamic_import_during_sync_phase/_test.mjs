import assert from 'node:assert';

await import('./dist/main.js');
// `import()` runs while `main` is still in its synchronous phase; `b` has to wait for `main`.
const { seen } = await globalThis.__dynamicSyncPhase;
assert.strictEqual(seen, 'ready');
