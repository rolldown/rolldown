import assert from 'node:assert/strict';
const fromEmitted = await (await import('./dist/e.js')).load();
const fromMain = await (await import('./dist/main.js')).load();
assert.equal(fromEmitted.A, 'Pq');
assert.equal(fromMain.A, 'Pq');
